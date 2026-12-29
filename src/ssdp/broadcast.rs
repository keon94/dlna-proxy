use log::{debug, info, warn};
use tokio::net::UdpSocket;
use tokio::time;

use std::borrow::Borrow as _;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use crate::ssdp::utils::InteractiveSSDP;
use crate::ssdp::SSDP_ADDRESS;

pub struct SSDPBroadcast {
    ssdp_socket: Arc<UdpSocket>,
    ssdp_helper: Arc<InteractiveSSDP>,
}

impl SSDPBroadcast {
    pub fn new(ssdp_socket: Arc<UdpSocket>, ssdp_helper: Arc<InteractiveSSDP>) -> Self {
        SSDPBroadcast {
            ssdp_socket,
            ssdp_helper,
        }
    }

    pub async fn do_ssdp_alive(&self) -> Result<()> {
        self.ssdp_helper
            .send_alive(self.ssdp_socket.borrow(), SSDP_ADDRESS)
            .await
    }

    /// Tell receivers that the server is going away. Gives up quickly, so stopping stays prompt.
    pub async fn say_goodbye(&self) {
        debug!(target: "dlnaproxy", "Stopping, sending ssdp:byebye!");

        let byebye = self.ssdp_helper.send_byebye(&self.ssdp_socket, SSDP_ADDRESS);
        match time::timeout(Duration::from_secs(2), byebye).await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => warn!(target: "dlnaproxy", "Failed to send ssdp:byebye: {:#}", msg),
            Err(_) => warn!(target: "dlnaproxy", "Timeout sending ssdp:byebye"),
        }
    }
}

/// Announce the server regularly. `report` gets the result of every announcement.
pub async fn broadcast_task(
    broadcaster: &SSDPBroadcast,
    period: Duration,
    report: impl Fn(&Result<()>),
) {
    debug!(target: "dlnaproxy", "About to schedule broadcast every {}s", period.as_secs());

    let mut interval = time::interval(period);
    // How the last announcement went. Only a change is worth more than a debug message.
    let mut last: Option<Result<(), String>> = None;

    loop {
        let result = broadcaster.do_ssdp_alive().await;
        report(&result);

        let outcome = result.map_err(|e| format!("{e:#}"));
        let changed = last.as_ref() != Some(&outcome);
        match &outcome {
            Ok(()) if changed => {
                info!(target: "dlnaproxy", "Announcing the server every {}s", period.as_secs())
            }
            Ok(()) => debug!(target: "dlnaproxy", "Announced the server"),
            // Keep going, the origin may come back online
            Err(e) if changed => {
                warn!(target: "dlnaproxy", "Couldn't send ssdp:alive: {}. Trying again every {}s.", e, period.as_secs())
            }
            Err(e) => debug!(target: "dlnaproxy", "Still couldn't send ssdp:alive: {}", e),
        }
        last = Some(outcome);

        interval.tick().await;
    }
}
