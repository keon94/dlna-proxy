//! Translates between the settings and what the window shows.

use std::net::{IpAddr, SocketAddr};

use anyhow::{anyhow, Context, Result};
use slint::SharedString;

use dlna_proxy::config::Settings;
use dlna_proxy::lan::ProxyAddress;

use crate::Form;

const LAN: i32 = 0;
const FIXED: i32 = 1;
const ANNOUNCE_ONLY: i32 = 2;

const DEFAULT_PORT: &str = "8200";

pub fn from_settings(settings: &Settings) -> Form {
    let text = |value: &Option<String>| SharedString::from(value.as_deref().unwrap_or_default());
    let number = |value: Option<u64>| value.map(|n| n.to_string()).unwrap_or_default().into();

    let is_new = settings.description_url.is_none();
    let (address_mode, fixed_ip, port) = match settings.proxy.as_deref().map(str::parse) {
        None if is_new => (LAN, String::new(), DEFAULT_PORT.into()),
        None => (ANNOUNCE_ONLY, String::new(), DEFAULT_PORT.into()),
        Some(Ok(ProxyAddress::Lan { port })) => (LAN, String::new(), port.to_string()),
        Some(Ok(ProxyAddress::Fixed(address))) => (FIXED, address.ip().to_string(), address.port().to_string()),
        // Not valid, so show it for correction
        Some(Err(_)) => (FIXED, settings.proxy.clone().unwrap_or_default(), String::new()),
    };

    Form {
        description_url: text(&settings.description_url),
        name: text(&settings.name),
        name_suffix: text(&settings.name_suffix),
        address_mode,
        fixed_ip: fixed_ip.into(),
        port: port.into(),
        allow_path: text(&settings.allow_path),
        period: number(settings.period),
        connect_timeout: number(settings.connect_timeout),
        proxy_timeout: number(settings.proxy_timeout),
        iface: text(&settings.iface),
        log_level: settings.verbose.unwrap_or(if is_new { 1 } else { 0 }).min(3).into(),
    }
}

/// Settings that the window doesn't show are kept from `current`.
pub fn to_settings(form: &Form, current: &Settings) -> Result<Settings> {
    let text = |value: &SharedString| Some(value.trim().to_string()).filter(|v| !v.is_empty());
    let number = |value: &SharedString, what: &str| {
        text(value)
            .map(|v| v.parse::<u64>().map_err(|_| anyhow!("{what} must be a whole number of seconds")))
            .transpose()
    };

    let port = || match form.port.trim().parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(anyhow!("The port must be a number from 1 to 65535")),
    };
    let proxy = match form.address_mode {
        LAN => Some(ProxyAddress::Lan { port: port()? }),
        FIXED => {
            let ip: IpAddr = form.fixed_ip.trim().parse().context("The fixed address isn't an IP address")?;
            Some(ProxyAddress::Fixed(SocketAddr::new(ip, port()?)))
        }
        _ => None,
    };
    // These only work when relaying, and their fields are disabled otherwise
    let when_relaying = |value: &SharedString| proxy.and_then(|_| text(value));

    Ok(Settings {
        description_url: text(&form.description_url),
        name: when_relaying(&form.name),
        name_suffix: when_relaying(&form.name_suffix),
        allow_path: when_relaying(&form.allow_path),
        proxy: proxy.map(|address| address.to_string()),
        period: number(&form.period, "The time between announcements")?,
        connect_timeout: number(&form.connect_timeout, "The wait for the description")?,
        proxy_timeout: number(&form.proxy_timeout, "The wait when connecting")?,
        iface: text(&form.iface),
        verbose: Some(form.log_level.clamp(0, 3) as u8),
        ..current.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_and_reads_back_the_same_settings() {
        let settings = Settings {
            description_url: Some("https://media.example.com/dlna/d.xml".into()),
            period: Some(10),
            proxy: Some("auto:8096".into()),
            allow_path: Some("/dlna/".into()),
            verbose: Some(1),
            name: Some("Films".into()),
            // Not shown in the window
            stream_timeout: Some(60),
            wait: Some(30),
            ..Settings::default()
        };
        for proxy in ["auto:8096", "192.0.2.5:8200", "[::1]:8200"] {
            let settings = Settings { proxy: Some(proxy.into()), ..settings.clone() };
            assert_eq!(to_settings(&from_settings(&settings), &settings).unwrap(), settings);
        }
    }

    #[test]
    fn only_announcing_drops_what_needs_a_relay() {
        let mut form = from_settings(&Settings::default());
        form.name = "Films".into();
        form.address_mode = ANNOUNCE_ONLY;
        let settings = to_settings(&form, &Settings::default()).unwrap();
        assert_eq!((settings.proxy, settings.name), (None, None));
    }

    #[test]
    fn explains_bad_input() {
        let form = from_settings(&Settings::default());
        for bad in [
            Form { port: "0".into(), ..form.clone() },
            Form { port: "x".into(), ..form.clone() },
            Form { address_mode: FIXED, fixed_ip: "here".into(), ..form.clone() },
            Form { period: "soon".into(), ..form.clone() },
        ] {
            assert!(to_settings(&bad, &Settings::default()).is_err());
        }
    }
}
