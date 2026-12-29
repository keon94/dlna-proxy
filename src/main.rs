mod config;
mod lan;
mod origin;
mod request;
mod ssdp;
mod tcp_proxy;

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use config::Config;

use reqwest::Url;

use anyhow::{Context, Result};
use clap::{ArgAction, Parser};
use log::{debug, info, trace, warn};
use ssdp::main_task;
use tokio::{task::JoinHandle, time::sleep};

use crate::lan::{LanWatcher, ProxyAddress};
use crate::origin::Origin;
use crate::ssdp::{broadcast::wait_for_shutdown_signal, SSDPManager};
use crate::tcp_proxy::TCPProxy;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long to wait before trying again when the proxy can't start on the current LAN address.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// Broadcast ssdp:alive messages on the local network's multicast SSDP channel on behalf of a remote DLNA server.
#[derive(Parser, Debug)]
#[clap(author, version, about, long_about = None)]
struct CommandLineConf {
    /// TOML config file.
    #[clap(short, long, value_name = "/path/to/config.conf", conflicts_with_all(&["description_url", "interval", "proxy", "allow_path", "name", "name_suffix"]))]
    config: Option<PathBuf>,

    /// URL pointing to the remote DLNA server's root XML description.
    #[clap(short = 'u', long, value_name = "URL", required_unless_present("config"), value_parser = Url::parse)]
    description_url: Option<Url>,

    /// Interval at which we will check the remote server's presence and broadcast on its behalf, in seconds.
    #[clap(short = 'd', long, value_name = "DURATION")]
    interval: Option<u64>,

    /// Address where to bind proxy. "auto:PORT" uses this machine's LAN address and follows it when it changes.
    #[clap(short = 'p', long, value_name = "IP:PORT|auto:PORT")]
    proxy: Option<ProxyAddress>,

    /// Only relay requests for paths starting with this prefix (requires --proxy).
    #[clap(long, value_name = "PREFIX")]
    allow_path: Option<String>,

    /// Network interface on which to broadcast (Linux/Android only; requires root or CAP_NET_RAW).
    #[clap(short, long, value_name = "IFACE")]
    iface: Option<String>,

    /// Wait for remote server to become available at startup. Retries every SECONDS (default: 30).
    #[clap(short = 'w', long, value_name = "SECONDS", default_missing_value = "30", num_args = 0..=1)]
    wait: Option<u64>,

    /// HTTP connect timeout for fetching XML description, in seconds.
    #[clap(long, value_name = "SECONDS")]
    connect_timeout: Option<u64>,

    /// TCP connect timeout for proxy connections to origin, in seconds.
    #[clap(long, value_name = "SECONDS")]
    proxy_timeout: Option<u64>,

    /// TCP read/write timeout for active proxy streams, in seconds.
    #[clap(long, value_name = "SECONDS")]
    stream_timeout: Option<u64>,

    /// Replace the server's announced name (requires --proxy).
    #[clap(short = 'n', long, value_name = "NAME", conflicts_with = "name_suffix")]
    name: Option<String>,

    /// Append text to the server's announced name (requires --proxy).
    #[clap(short = 's', long, value_name = "TEXT")]
    name_suffix: Option<String>,

    /// Verbosity level. The more v, the more verbose.
    #[clap(short, long, action=ArgAction::Count)]
    verbose: u8,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = CommandLineConf::parse();

    let config = Config::try_from(args)?;

    init_logging(config.verbose)?;

    println!("dlna-proxy v{}", VERSION);

    match config.proxy {
        None => run(&config, None).await,
        Some(ProxyAddress::Fixed(address)) => run(&config, Some(address)).await,
        Some(ProxyAddress::Lan { port }) => run_on_lan(&config, port).await,
    }
}

/// Run on the machine's LAN address, starting over whenever that address changes.
async fn run_on_lan(config: &Config, port: u16) -> Result<()> {
    let mut lan = LanWatcher::new().await?;

    loop {
        let Some(ip) = lan.current() else {
            info!(target: "dlnaproxy", "No local network found, waiting for one");
            tokio::select! {
                _ = lan.changed() => continue,
                signal = wait_for_shutdown_signal() => return signal.map(|_| ()),
            }
        };

        info!(target: "dlnaproxy", "Using LAN address {}", ip);
        tokio::select! {
            // The network can need a moment after an address change, e.g. until DNS works
            result = run(config, Some(SocketAddr::new(ip.into(), port))) => {
                if let Err(e) = result {
                    warn!(target: "dlnaproxy", "Couldn't start on {}: {:#}. Retrying in {}s.", ip, e, RETRY_DELAY.as_secs());
                }
                tokio::select! {
                    _ = sleep(RETRY_DELAY) => {}
                    _ = lan.changed() => {}
                    signal = wait_for_shutdown_signal() => return signal.map(|_| ()),
                }
            }
            _ = lan.changed() => {
                info!(target: "dlnaproxy", "LAN address changed, restarting");
            }
        }
    }
}

/// Stops a background task when it goes out of scope.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Relay and announce the remote server until shutdown. Everything stops when the future is dropped.
async fn run(config: &Config, proxy: Option<SocketAddr>) -> Result<()> {
    let ssdp_interface = ssdp::multicast_interface(proxy, config.broadcast_iface.as_deref())?;
    let mut url = config.description_url.clone();
    let tls = origin::tls_client_config()?;

    let _tcp_proxy = if let Some(proxy_addr) = proxy {
        let server_addrs = config::sockaddrs_from_url(&url)?;
        let server_addr = server_addrs[0];
        trace!(target: "dlnaproxy", "Resolved origin addresses: {:?}", server_addrs);

        let origin = Origin::new(&url, server_addr, tls.clone())?;

        // Clients on the LAN talk plain HTTP to us, whatever the origin uses.
        // The scheme goes first: it decides which port counts as the default.
        url.set_scheme("http").unwrap();
        url.set_ip_host(proxy_addr.ip()).unwrap();
        url.set_port(Some(proxy_addr.port())).unwrap();

        let proxy = TCPProxy::new(
            config.proxy_timeout,
            config.stream_timeout,
            server_addrs,
            origin,
            proxy_addr,
            config.name_override.clone(),
            config.allow_path.clone(),
        );

        trace!(target: "dlnaproxy", "server: {}", server_addr);

        Some(AbortOnDrop(proxy.start(server_addr, proxy_addr).await?))
    } else {
        None
    };

    debug!(target: "dlnaproxy", "Desc URL: '{}', interval: {}s, verbosity: {}", url, config.period.as_secs(), config.verbose);

    let wait_mode = config.wait.is_some();
    let ssdp = SSDPManager::new(
        url.as_str(),
        config.period,
        Some(config.connect_timeout),
        config.broadcast_iface.clone(),
        ssdp_interface,
        tls,
    )
    .await?;

    main_task(ssdp, wait_mode).await
}

fn init_logging(verbosity: log::LevelFilter) -> Result<()> {
    let dispatcher = fern::Dispatch::new().
        format(|out, message, record| {
            out.finish(format_args!(
                "{}[{}][{}] {}",
                chrono::Local::now().format("[%Y-%m-%d][%H:%M:%S]"),
                record.target(),
                record.level(),
                message
            ))
        }).
        // by default only accept warning messages from libraries so we don't spam
        level(log::LevelFilter::Warn).
        // but accept Info and Debug and Trace for our app.
        level_for("dlnaproxy", verbosity);

    #[cfg(windows)]
    let (dispatcher, log_path) = {
        let log_path = std::env::current_exe()
            .context("Could not locate executable for Windows log file")?
            .with_extension("log");
        let log_file = fern::log_file(&log_path)
            .with_context(|| format!("Could not open log file {}", log_path.display()))?;
        (dispatcher.chain(log_file), log_path)
    };

    dispatcher
        .chain(std::io::stdout())
        .apply()
        .context("Failed to configure logging")?;

    #[cfg(windows)]
    log::info!(target: "dlnaproxy", "Writing logs to {}", log_path.display());

    Ok(())
}
