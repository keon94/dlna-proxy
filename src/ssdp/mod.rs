use socket2::{Domain, Protocol, Socket, Type};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::net::UdpSocket;

use anyhow::{Context, Result};
use tokio_rustls::rustls::ClientConfig;

use log::{info, warn};

#[cfg(any(target_os = "android", target_os = "linux"))]
use std::os::fd::AsFd as _;

#[cfg(any(target_os = "android", target_os = "linux"))]
use nix::sys::socket::{self, sockopt::BindToDevice};

use broadcast::broadcast_task;
use listener::listen_task;

use crate::relay::StopSignal;
use crate::ssdp::broadcast::SSDPBroadcast;
use crate::ssdp::utils::InteractiveSSDP;

pub mod broadcast;
mod error;
pub mod listener;
pub mod packet;
pub mod utils;

// Listen socket binds to port 1900 to receive M-SEARCH queries
pub static LISTEN_ADDRESS: (Ipv4Addr, u16) = (Ipv4Addr::new(0, 0, 0, 0), 1900);

// Broadcast socket uses ephemeral port - some clients/network equipment
// ignore NOTIFY packets originating from port 1900
pub static BROADCAST_ADDRESS: (Ipv4Addr, u16) = (Ipv4Addr::new(0, 0, 0, 0), 0);

pub static SSDP_ADDRESS: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 1900);

/// Longest time to wait for the whole description, from connecting to the last byte
const DESCRIPTION_TIMEOUT: Duration = Duration::from_secs(15);

pub struct SSDPManager {
    broadcast_period: Duration,
    listen_socket: Arc<UdpSocket>,
    broadcast_socket: Arc<UdpSocket>,
    interactive_ssdp: Arc<InteractiveSSDP>,
    broadcaster: Arc<SSDPBroadcast>,
}

impl SSDPManager {
    pub async fn new(
        endpoint_desc_url: &str,
        broadcast_period: Duration,
        connect_timeout: Option<Duration>,
        broadcast_iface: Option<String>,
        multicast_interface: Ipv4Addr,
        tls: ClientConfig,
    ) -> Result<Self> {
        let mut http_client = http_client_builder(DESCRIPTION_TIMEOUT).tls_backend_preconfigured(tls);

        if let Some(timeout) = connect_timeout {
            http_client = http_client.connect_timeout(timeout);
        }

        let http_client = http_client.build().context("Failed to build HTTP client")?;

        let (listen_socket, broadcast_socket) =
            ssdp_sockets(broadcast_iface, multicast_interface).await?;

        let cache_max_age = match broadcast_period.as_secs() {
            n if n < 20 => 20,
            n => n * 2,
        } as usize;

        let interactive_ssdp = Arc::new(InteractiveSSDP::new(
            http_client,
            endpoint_desc_url,
            cache_max_age,
        ));

        let broadcaster = Arc::new(SSDPBroadcast::new(
            broadcast_socket.clone(),
            interactive_ssdp.clone(),
        ));

        Ok(SSDPManager {
            broadcast_period,
            listen_socket,
            broadcast_socket,
            interactive_ssdp,
            broadcaster,
        })
    }
}

pub fn multicast_interface(proxy: Option<SocketAddr>, iface: Option<&str>) -> Result<Ipv4Addr> {
    #[cfg(target_os = "windows")]
    if iface.is_some() {
        anyhow::bail!("--iface is not supported on Windows; use a concrete IPv4 --proxy address to select the SSDP interface");
    }

    #[cfg(not(target_os = "windows"))]
    let _ = iface;

    // A device binding takes precedence over the proxy address on Linux and Android.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if iface.is_some() {
        return Ok(Ipv4Addr::UNSPECIFIED);
    }

    Ok(match proxy {
        Some(SocketAddr::V4(addr)) if !addr.ip().is_unspecified() => *addr.ip(),
        _ => Ipv4Addr::UNSPECIFIED,
    })
}

async fn ssdp_sockets(
    broadcast_iface: Option<String>,
    multicast_interface: Ipv4Addr,
) -> Result<(Arc<UdpSocket>, Arc<UdpSocket>)> {
    // Create listen socket using socket2 to set SO_REUSEADDR/SO_REUSEPORT BEFORE binding
    let listen_socket = {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            .context("Failed to create listen socket")?;

        // Windows delivers multicast to sockets sharing this group and port when
        // SO_REUSEADDR is set before bind. Do not set SO_EXCLUSIVEADDRUSE.
        socket
            .set_reuse_address(true)
            .context("Failed to set SO_REUSEADDR on listen socket")?;

        if !multicast_interface.is_unspecified() {
            socket
                .set_multicast_if_v4(&multicast_interface)
                .context("Failed to set IP_MULTICAST_IF on listen socket")?;
        }

        // On Linux, also set SO_REUSEPORT for multicast
        #[cfg(target_os = "linux")]
        socket
            .set_reuse_port(true)
            .context("Failed to set SO_REUSEPORT on listen socket")?;

        // Bind to port 1900 for M-SEARCH queries
        let addr = SocketAddrV4::new(LISTEN_ADDRESS.0, LISTEN_ADDRESS.1);
        socket
            .bind(&addr.into())
            .context("Failed to bind SSDP listen socket")?;

        socket
            .set_nonblocking(true)
            .context("Failed to set non-blocking on listen socket")?;

        // Convert to tokio UdpSocket
        let std_socket: std::net::UdpSocket = socket.into();
        UdpSocket::from_std(std_socket).context("Failed to convert listen socket to tokio")?
    };

    // Create broadcast socket using socket2
    let broadcast_socket = {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            .context("Failed to create broadcast socket")?;

        socket
            .set_reuse_address(true)
            .context("Failed to set SO_REUSEADDR on broadcast socket")?;

        if !multicast_interface.is_unspecified() {
            socket
                .set_multicast_if_v4(&multicast_interface)
                .context("Failed to set IP_MULTICAST_IF on broadcast socket")?;
        }

        #[cfg(target_os = "linux")]
        socket
            .set_reuse_port(true)
            .context("Failed to set SO_REUSEPORT on broadcast socket")?;

        // On Windows, bind the selected address so unicast M-SEARCH responses
        // and multicast announcements use the same LAN source address.
        #[cfg(target_os = "windows")]
        let bind_ip = if multicast_interface.is_unspecified() {
            BROADCAST_ADDRESS.0
        } else {
            multicast_interface
        };
        #[cfg(not(target_os = "windows"))]
        let bind_ip = BROADCAST_ADDRESS.0;

        let addr = SocketAddrV4::new(bind_ip, BROADCAST_ADDRESS.1);
        socket
            .bind(&addr.into())
            .context("Failed to bind SSDP broadcast socket")?;

        socket
            .set_nonblocking(true)
            .context("Failed to set non-blocking on broadcast socket")?;

        let std_socket: std::net::UdpSocket = socket.into();
        UdpSocket::from_std(std_socket).context("Failed to convert broadcast socket to tokio")?
    };

    if let Some(_iface) = broadcast_iface {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            let iface: std::ffi::OsString = std::ffi::OsString::from(_iface);

            socket::setsockopt(&listen_socket.as_fd(), BindToDevice, &iface)
                .context("Failed to set SO_BINDTODEVICE on listen socket.")?;

            socket::setsockopt(&broadcast_socket.as_fd(), BindToDevice, &iface)
                .context("Failed to set SO_BINDTODEVICE on broadcast socket.")?;
        }

        #[cfg(target_os = "macos")]
        panic!("Cannot set broadcast address on MacOS (yet)")
    }

    if multicast_interface.is_unspecified() {
        info!(target: "dlnaproxy", "SSDP multicast interface address: OS default");
    } else {
        info!(target: "dlnaproxy", "SSDP multicast interface address: {}", multicast_interface);
    }

    listen_socket
        .join_multicast_v4(SSDP_ADDRESS.0, multicast_interface)
        .context("Failed to join SSDP multicast group on listen socket.")?;

    broadcast_socket
        .join_multicast_v4(SSDP_ADDRESS.0, multicast_interface)
        .context("Failed to join SSDP multicast group on broadcast socket.")?;

    Ok((Arc::new(listen_socket), Arc::new(broadcast_socket)))
}

/// Announcements and search replies wait for the description, so a request must never hang.
/// A connection can die silently, e.g. when the computer sleeps.
fn http_client_builder(timeout: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder().timeout(timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn description_request_gives_up_on_a_silent_server() {
        // Accepts connections, but never answers
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        let client = http_client_builder(Duration::from_millis(200))
            .tls_backend_preconfigured(crate::origin::tls_client_config().unwrap())
            .build()
            .unwrap();

        let result = tokio::time::timeout(Duration::from_secs(5), client.get(url).send())
            .await
            .expect("request hung");
        assert!(result.unwrap_err().is_timeout());
    }

    #[test]
    fn proxy_address_selects_multicast_interface() {
        let proxy = "192.0.2.10:8096".parse().unwrap();
        assert_eq!(
            multicast_interface(Some(proxy), None).unwrap(),
            Ipv4Addr::new(192, 0, 2, 10)
        );
    }

    #[test]
    fn fallback_uses_os_default() {
        for proxy in [
            None,
            Some("0.0.0.0:8096".parse().unwrap()),
            Some("[::1]:8096".parse().unwrap()),
        ] {
            assert_eq!(
                multicast_interface(proxy, None).unwrap(),
                Ipv4Addr::UNSPECIFIED
            );
        }
    }

    #[cfg(any(target_os = "android", target_os = "linux"))]
    #[test]
    fn device_override_takes_precedence() {
        let proxy = "192.0.2.10:8096".parse().unwrap();
        assert_eq!(
            multicast_interface(Some(proxy), Some("eth0")).unwrap(),
            Ipv4Addr::UNSPECIFIED
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_rejects_unsupported_device_override() {
        assert!(multicast_interface(None, Some("Ethernet")).is_err());
    }
}

/// Announce the server and answer searches until stopped, then say goodbye.
pub async fn main_task(
    ssdp: SSDPManager,
    wait_mode: bool,
    report: impl Fn(&Result<()>),
    stop: &StopSignal,
) {
    let broadcaster = ssdp.broadcaster.clone();

    tokio::select! {
        _ = announce_and_answer(ssdp, wait_mode, report) => {}
        _ = stop.stopped() => broadcaster.say_goodbye().await,
    }
}

async fn announce_and_answer(ssdp: SSDPManager, wait_mode: bool, report: impl Fn(&Result<()>)) {
    info!(target: "dlnaproxy", "Launched main task...");

    // Send initial byebye to clear any cache on listening devices.
    // Skip this in wait mode since server may not be available yet -
    // the broadcast loop will handle retries.
    if wait_mode {
        info!(target: "dlnaproxy", "Wait mode enabled, skipping initial ssdp:byebye");
    } else if let Err(e) = ssdp
        .interactive_ssdp
        .send_byebye(&ssdp.broadcast_socket, SSDP_ADDRESS)
        .await
    {
        warn!(target: "dlnaproxy", "Failed to send initial ssdp:byebye: {:#}", e);
    }


    // On Windows, keep port 1900 for multicast reception only. Sending unicast
    // replies from the ephemeral socket avoids sharing unicast traffic on port 1900.
    #[cfg(target_os = "windows")]
    let response_socket = ssdp.broadcast_socket.clone();
    #[cfg(not(target_os = "windows"))]
    let response_socket = ssdp.listen_socket.clone();

    // Run both here rather than in spawned tasks, so that they stop along with this one
    tokio::join!(
        broadcast_task(&ssdp.broadcaster, ssdp.broadcast_period, report),
        listen_task(
            ssdp.listen_socket,
            response_socket,
            ssdp.interactive_ssdp.clone(),
        ),
    );
}
