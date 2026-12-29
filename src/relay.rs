//! Runs the relay until it is told to stop, and reports how it is doing.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Result;
use log::{debug, info, trace, warn};
use tokio::{sync::watch, task::JoinHandle, time::sleep};

use crate::config::{self, Config};
use crate::lan::{LanWatcher, ProxyAddress};
use crate::origin::{self, Origin};
use crate::ssdp::{self, main_task, SSDPManager};
use crate::tcp_proxy::TCPProxy;

/// How long to wait before trying again when the proxy can't start on the current LAN address.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// What the relay is doing right now.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Stopped,
    Starting,
    /// No local network to relay to.
    NoNetwork,
    /// The server answers and is being announced.
    Running { address: Option<SocketAddr> },
    /// The relay runs, but the server doesn't answer.
    ServerUnreachable { reason: String },
    /// The relay couldn't start. It tries again if it follows the LAN address.
    Failed { reason: String },
}

/// Tells the relay to stop. Any number of tasks can wait for it.
#[derive(Clone)]
pub struct StopSignal(watch::Receiver<bool>);

impl StopSignal {
    /// Sending `true`, or dropping the sender, stops the relay.
    pub fn new() -> (watch::Sender<bool>, Self) {
        let (sender, receiver) = watch::channel(false);
        (sender, StopSignal(receiver))
    }

    pub async fn stopped(&self) {
        let _ = self.0.clone().wait_for(|stop| *stop).await;
    }
}

/// Relay and announce the server. Returns once stopped, or if a fixed address can't be used.
pub async fn start(config: &Config, status: &watch::Sender<Status>, stop: StopSignal) -> Result<()> {
    status.send_replace(Status::Starting);
    let result = match config.proxy {
        None => run(config, None, status, &stop).await,
        Some(ProxyAddress::Fixed(address)) => run(config, Some(address), status, &stop).await,
        Some(ProxyAddress::Lan { port }) => run_on_lan(config, port, status, &stop).await,
    };
    if let Err(e) = &result {
        status.send_replace(Status::Failed { reason: format!("{e:#}") });
    }
    result
}

/// Keep the relay running with the latest wanted settings, or stopped while there are none.
/// Returns once the sender of `wanted` is gone and the relay has stopped.
pub async fn supervise(mut wanted: watch::Receiver<Option<Arc<Config>>>, status: watch::Sender<Status>) {
    loop {
        let config = wanted.borrow_and_update().clone();

        let still_wanted = match config {
            None => {
                status.send_replace(Status::Stopped);
                wanted.changed().await
            }
            Some(config) => {
                let (stop_sender, stop) = StopSignal::new();
                let relay = start(&config, &status, stop);
                tokio::pin!(relay);

                tokio::select! {
                    // Only ends by itself if it can't start, e.g. because the port is taken
                    _ = &mut relay => tokio::select! {
                        _ = sleep(RETRY_DELAY) => Ok(()),
                        changed = wanted.changed() => changed,
                    },
                    changed = wanted.changed() => {
                        stop_sender.send_replace(true);
                        let _ = relay.await;
                        changed
                    }
                }
            }
        };

        if still_wanted.is_err() {
            status.send_replace(Status::Stopped);
            return;
        }
    }
}

/// Run on the machine's LAN address, starting over whenever that address changes.
async fn run_on_lan(
    config: &Config,
    port: u16,
    status: &watch::Sender<Status>,
    stop: &StopSignal,
) -> Result<()> {
    let mut lan = LanWatcher::new().await?;

    loop {
        let Some(ip) = lan.current() else {
            info!(target: "dlnaproxy", "No local network found, waiting for one");
            status.send_replace(Status::NoNetwork);
            tokio::select! {
                _ = lan.changed() => continue,
                _ = stop.stopped() => return Ok(()),
            }
        };

        info!(target: "dlnaproxy", "Using LAN address {}", ip);
        tokio::select! {
            // The network can need a moment after an address change, e.g. until DNS works
            result = run(config, Some(SocketAddr::new(ip.into(), port)), status, stop) => {
                let Err(e) = result else { return Ok(()) };
                warn!(target: "dlnaproxy", "Couldn't start on {}: {:#}. Retrying in {}s.", ip, e, RETRY_DELAY.as_secs());
                status.send_replace(Status::Failed { reason: format!("{e:#}") });
                tokio::select! {
                    _ = sleep(RETRY_DELAY) => {}
                    _ = lan.changed() => {}
                    _ = stop.stopped() => return Ok(()),
                }
            }
            _ = lan.changed() => {
                info!(target: "dlnaproxy", "LAN address changed, restarting");
            }
        }
        status.send_replace(Status::Starting);
    }
}

/// Stops a background task when it goes out of scope.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Relay and announce the remote server until stopped. Everything also stops when the future is dropped.
async fn run(
    config: &Config,
    proxy: Option<SocketAddr>,
    status: &watch::Sender<Status>,
    stop: &StopSignal,
) -> Result<()> {
    let ssdp_interface = ssdp::multicast_interface(proxy, config.broadcast_iface.as_deref())?;
    let mut url = config.description_url.clone();
    let tls = origin::tls_client_config()?;

    let _tcp_proxy = if let Some(proxy_addr) = proxy {
        // Looking up the name can block for a while, e.g. without a network
        let lookup_url = url.clone();
        let lookup = tokio::task::spawn_blocking(move || config::sockaddrs_from_url(&lookup_url));
        let server_addrs = tokio::select! {
            found = lookup => found??,
            _ = stop.stopped() => return Ok(()),
        };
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

    let report = |announced: &Result<()>| {
        let now = match announced {
            Ok(()) => Status::Running { address: proxy },
            Err(e) => Status::ServerUnreachable { reason: format!("{e:#}") },
        };
        // Only wake the listeners when something changed
        status.send_if_modified(|current| {
            let changed = *current != now;
            *current = now;
            changed
        });
    };

    main_task(ssdp, wait_mode, report, stop).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    const DESCRIPTION: &str = "<root><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType>\
        <friendlyName>Films</friendlyName><UDN>uuid:1</UDN></device></root>";

    /// Serves the description, except under /endless, which never finishes.
    async fn media_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = vec![0; 4096];
                    let n = stream.read(&mut request).await.unwrap_or(0);
                    let endless = request[..n].starts_with(b"GET /endless");
                    let length = if endless { 1_000_000_000 } else { DESCRIPTION.len() };
                    let kind = if endless { "video/mp4" } else { "text/xml" };
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(DESCRIPTION.as_bytes()).await;
                    if endless {
                        std::future::pending::<()>().await;
                    }
                });
            }
        });
        address
    }

    async fn free_port() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap()
    }

    fn config(server: SocketAddr, proxy: SocketAddr) -> Option<Arc<Config>> {
        let settings = Settings {
            description_url: Some(format!("http://{server}/d.xml")),
            proxy: Some(proxy.to_string()),
            period: Some(1),
            ..Settings::default()
        };
        Some(Arc::new(settings.try_into().unwrap()))
    }

    async fn wait_for(status: &mut watch::Receiver<Status>, wanted: impl Fn(&Status) -> bool) -> Status {
        let found = timeout(Duration::from_secs(10), status.wait_for(|s| wanted(s))).await;
        found.expect("status never came").unwrap().clone()
    }

    #[tokio::test]
    async fn applies_new_settings_and_stops() {
        let server = media_server().await;
        let (first, second) = (free_port().await, free_port().await);
        let (wanted, receiver) = watch::channel(config(server, first));
        let status_sender = watch::Sender::new(Status::Stopped);
        let mut status = status_sender.subscribe();
        let supervisor = tokio::spawn(supervise(receiver, status_sender));

        wait_for(&mut status, |s| *s == Status::Running { address: Some(first) }).await;

        // Another port takes over and the first one is free again
        wanted.send_replace(config(server, second));
        wait_for(&mut status, |s| *s == Status::Running { address: Some(second) }).await;
        assert!(TcpStream::connect(first).await.is_err());

        // Stopping also ends what is playing
        let mut player = TcpStream::connect(second).await.unwrap();
        player.write_all(b"GET /endless HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        assert!(player.read(&mut [0; 16]).await.unwrap() > 0);
        wanted.send_replace(None);
        wait_for(&mut status, |s| *s == Status::Stopped).await;
        let mut rest = Vec::new();
        let ended = timeout(Duration::from_secs(5), player.read_to_end(&mut rest)).await;
        assert!(ended.is_ok(), "playback went on after stopping");
        assert!(TcpStream::connect(second).await.is_err());

        // And it can start again, then shut down for good
        wanted.send_replace(config(server, first));
        wait_for(&mut status, |s| *s == Status::Running { address: Some(first) }).await;
        drop(wanted);
        timeout(Duration::from_secs(5), supervisor).await.expect("did not shut down").unwrap();
        assert_eq!(*status.borrow(), Status::Stopped);
    }

    #[tokio::test]
    async fn reports_a_missing_server_and_a_taken_port() {
        let (nobody, port) = (free_port().await, free_port().await);
        let (wanted, receiver) = watch::channel(config(nobody, port));
        let status_sender = watch::Sender::new(Status::Stopped);
        let mut status = status_sender.subscribe();
        tokio::spawn(supervise(receiver, status_sender));
        wait_for(&mut status, |s| matches!(s, Status::ServerUnreachable { .. })).await;

        let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
        wanted.send_replace(config(nobody, taken.local_addr().unwrap()));
        wait_for(&mut status, |s| matches!(s, Status::Failed { .. })).await;
    }
}
