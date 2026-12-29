use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{ArgAction, Parser};
use log::{info, warn};
use reqwest::Url;
use tokio::{signal, sync::watch};

#[cfg(unix)]
use tokio::signal::unix::{signal as unix_signal, SignalKind};

use dlna_proxy::config::{Config, Settings};
use dlna_proxy::lan::ProxyAddress;
use dlna_proxy::relay::{self, Status, StopSignal};

const VERSION: &str = env!("CARGO_PKG_VERSION");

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

impl CommandLineConf {
    fn into_settings(self) -> Result<Settings> {
        if let Some(path) = self.config {
            return Settings::load(&path);
        }
        Ok(Settings {
            description_url: self.description_url.map(String::from),
            period: self.interval,
            proxy: self.proxy.map(|address| address.to_string()),
            allow_path: self.allow_path,
            verbose: Some(self.verbose),
            iface: self.iface,
            wait: self.wait,
            connect_timeout: self.connect_timeout,
            proxy_timeout: self.proxy_timeout,
            stream_timeout: self.stream_timeout,
            name: self.name,
            name_suffix: self.name_suffix,
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::try_from(CommandLineConf::parse().into_settings()?)?;

    init_logging(config.verbose)?;

    println!("dlna-proxy v{}", VERSION);

    let (stop_sender, stop) = StopSignal::new();
    tokio::spawn(async move {
        match wait_for_shutdown_signal().await {
            Ok(name) => info!(target: "dlnaproxy", "{} received", name),
            Err(e) => {
                warn!(target: "dlnaproxy", "Failed to set up signal handler: {:#}. Shutdown handler disabled.", e);
                // Keep running since we can't catch signals
                std::future::pending::<()>().await;
            }
        }
        stop_sender.send_replace(true);
    });

    relay::start(&config, &watch::Sender::new(Status::Stopped), stop).await?;
    info!(target: "dlnaproxy", "Exiting!");
    Ok(())
}

/// Waits for a shutdown signal (SIGINT or SIGTERM on Unix, Ctrl+C on Windows)
async fn wait_for_shutdown_signal() -> Result<&'static str> {
    #[cfg(unix)]
    {
        let mut sigterm = unix_signal(SignalKind::terminate())
            .context("Failed to install SIGTERM handler")?;

        tokio::select! {
            result = signal::ctrl_c() => {
                result.context("Failed to wait for SIGINT")?;
                Ok("SIGINT")
            }
            _ = sigterm.recv() => Ok("SIGTERM"),
        }
    }

    #[cfg(not(unix))]
    {
        signal::ctrl_c()
            .await
            .context("Failed to install Ctrl+C handler")?;
        Ok("Ctrl+C")
    }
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
