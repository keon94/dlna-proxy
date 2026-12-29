//! Finds this machine's address on the local network and reports when it changes.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    str::FromStr,
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use log::{debug, warn};
use netdev::interface::types::InterfaceType;
use netwatcher::{async_adapter::Tokio, AsyncWatch};
use tokio::time::sleep;

/// Address changes arrive in bursts, and the gateway is often known only after the address.
/// So look a few times after each change, then wait for the next one.
const SETTLE_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// Where to bind the TCP proxy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProxyAddress {
    /// A given address.
    Fixed(SocketAddr),
    /// This port on whatever address the machine currently has on its LAN.
    Lan { port: u16 },
}

impl fmt::Display for ProxyAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProxyAddress::Fixed(address) => address.fmt(f),
            ProxyAddress::Lan { port } => write!(f, "auto:{port}"),
        }
    }
}

impl FromStr for ProxyAddress {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        if let Some(port) = text.strip_prefix("auto:") {
            return match port.parse() {
                Ok(port) if port != 0 => Ok(ProxyAddress::Lan { port }),
                _ => Err(anyhow!("'{}' is not a valid port", port)),
            };
        }

        text.parse()
            .map(ProxyAddress::Fixed)
            .map_err(|_| anyhow!("expected IP:PORT or auto:PORT, got '{}'", text))
    }
}

struct Candidate {
    addresses: Vec<Ipv4Addr>,
    physical: bool,
    default_route: bool,
    index: u32,
}

/// A LAN is a network with a gateway, on something that behaves like Ethernet or Wi-Fi. That
/// leaves out VPN tunnels and the internal networks of WSL, Hyper-V and Docker.
fn lan_candidates() -> Vec<Candidate> {
    netdev::get_interfaces()
        .into_iter()
        .filter(|interface| {
            interface.is_up()
                && !interface.is_loopback()
                && !interface.is_tun()
                && matches!(
                    interface.if_type,
                    InterfaceType::Ethernet
                        | InterfaceType::GigabitEthernet
                        | InterfaceType::FastEthernetT
                        | InterfaceType::FastEthernetFx
                        | InterfaceType::Wireless80211
                        | InterfaceType::Bridge
                )
                && interface
                    .gateway
                    .as_ref()
                    .is_some_and(|gateway| !gateway.ipv4.is_empty())
        })
        .map(|interface| Candidate {
            addresses: interface.ipv4_addrs(),
            physical: interface.is_physical(),
            default_route: interface.default,
            index: interface.index,
        })
        .collect()
}

/// Keep the current address while it is still valid, so a second adapter doesn't cause a switch.
/// Otherwise prefer real hardware, then the default route.
fn choose(mut candidates: Vec<Candidate>, current: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    candidates.sort_by_key(|c| (!c.physical, !c.default_route, c.index));

    let mut addresses = candidates
        .into_iter()
        .flat_map(|c| c.addresses)
        .filter(|ip| !ip.is_link_local() && !ip.is_loopback() && !ip.is_unspecified());

    let first = addresses.next()?;
    match current {
        Some(current) if first == current || addresses.any(|ip| ip == current) => Some(current),
        _ => Some(first),
    }
}

/// Tracks the LAN address. Driven by the operating system's change notifications.
pub struct LanWatcher {
    watch: AsyncWatch,
    current: Option<Ipv4Addr>,
    /// A change was reported but not evaluated yet. Kept here so that dropping
    /// a `changed()` future halfway doesn't lose it.
    pending: bool,
    /// The current address went away, even if it has come back since. Sockets
    /// lose their multicast membership when that happens.
    lost: bool,
}

impl LanWatcher {
    pub async fn new() -> Result<Self> {
        let mut watch = netwatcher::watch_interfaces_async::<Tokio>()
            .context("Failed to watch network interfaces")?;
        // The first update is the present state. Reading it first means no later change is missed.
        watch.changed().await;

        let mut watcher = LanWatcher {
            watch,
            current: None,
            pending: false,
            lost: false,
        };
        watcher.current = detect(None).await;
        Ok(watcher)
    }

    pub fn current(&self) -> Option<Ipv4Addr> {
        self.current
    }

    /// Wait until sockets have to be set up again because the LAN address changed,
    /// appeared or went away. Can be dropped and called again without missing a change.
    pub async fn changed(&mut self) {
        loop {
            if !self.pending {
                let update = self.watch.changed().await;
                self.pending = true;
                self.lost |= self.current.is_some_and(|current| {
                    update
                        .addrs_removed()
                        .any(|(_, record)| record.ip == IpAddr::V4(current))
                });
            }

            for delay in SETTLE_DELAYS {
                sleep(delay).await;

                let found = detect(self.current).await;
                debug!(target: "dlnaproxy", "Network change: LAN address {:?} -> {:?}", self.current, found);

                if found != self.current || (self.lost && found.is_some()) {
                    // Without an address, stay pending: the gateway may still be on its way
                    self.pending = found.is_none();
                    self.lost = false;
                    self.current = found;
                    return;
                }
                if found.is_some() {
                    break;
                }
            }
            self.pending = false;
        }
    }
}

async fn detect(current: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    // Asks the operating system about every adapter, which can block for a moment
    tokio::task::spawn_blocking(move || choose(lan_candidates(), current))
        .await
        .unwrap_or_else(|e| {
            warn!(target: "dlnaproxy", "Failed to list network interfaces: {}", e);
            current
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIFI: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 51);
    const ETHERNET: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 220);
    const VIRTUAL: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);

    fn candidate(ip: Ipv4Addr, physical: bool, default_route: bool, index: u32) -> Candidate {
        Candidate {
            addresses: vec![ip],
            physical,
            default_route,
            index,
        }
    }

    #[test]
    fn parses_fixed_and_automatic_addresses() {
        assert_eq!(
            "192.0.2.51:8096".parse::<ProxyAddress>().unwrap(),
            ProxyAddress::Fixed("192.0.2.51:8096".parse().unwrap())
        );
        assert_eq!(
            "auto:8096".parse::<ProxyAddress>().unwrap(),
            ProxyAddress::Lan { port: 8096 }
        );
        for text in ["192.0.2.51:8096", "auto:8096"] {
            assert_eq!(text.parse::<ProxyAddress>().unwrap().to_string(), text);
        }
        for bad in ["auto", "auto:", "auto:0", "auto:70000", "auto:x", "192.0.2.51", ""] {
            assert!(bad.parse::<ProxyAddress>().is_err(), "{bad}");
        }
    }

    #[test]
    fn prefers_hardware_then_default_route() {
        let chosen = choose(
            vec![
                candidate(VIRTUAL, false, true, 1),
                candidate(WIFI, true, false, 2),
                candidate(ETHERNET, true, true, 3),
            ],
            None,
        );
        assert_eq!(chosen, Some(ETHERNET));
    }

    #[test]
    fn keeps_a_current_address_that_is_still_valid() {
        let adapters = || {
            vec![
                candidate(ETHERNET, true, true, 1),
                candidate(WIFI, true, false, 2),
            ]
        };
        assert_eq!(choose(adapters(), Some(WIFI)), Some(WIFI));
        assert_eq!(choose(adapters(), Some(ETHERNET)), Some(ETHERNET));
        assert_eq!(choose(adapters(), Some(VIRTUAL)), Some(ETHERNET));
    }

    #[test]
    fn ignores_addresses_without_a_network() {
        let unusable = candidate(Ipv4Addr::new(169, 254, 1, 1), true, true, 1);
        assert_eq!(choose(vec![unusable], None), None);
        assert_eq!(choose(vec![], Some(WIFI)), None);
    }
}
