use anyhow::{anyhow, Context, Result};
use std::{
    fs,
    net::{SocketAddr, ToSocketAddrs as _},
    path::Path,
    time,
};

use reqwest::Url;
use serde::Deserialize;

use crate::lan::ProxyAddress;
use crate::tcp_proxy::NameOverride;

/// The settings as written in the config file or on the command line, not checked yet.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Settings {
    pub description_url: Option<String>,
    pub period: Option<u64>,
    pub proxy: Option<String>,
    pub allow_path: Option<String>,
    pub verbose: Option<u8>,
    pub iface: Option<String>,
    pub wait: Option<u64>,
    pub connect_timeout: Option<u64>,
    pub proxy_timeout: Option<u64>,
    pub stream_timeout: Option<u64>,
    pub name: Option<String>,
    pub name_suffix: Option<String>,
}

impl Settings {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).context("Could not open/read config file.")?;
        toml::from_str(&text).context("failed to parse config file.")
    }

    pub fn log_level(&self) -> log::LevelFilter {
        match self.verbose {
            None | Some(0) => log::LevelFilter::Warn,
            Some(1) => log::LevelFilter::Info,
            Some(2) => log::LevelFilter::Debug,
            Some(_) => log::LevelFilter::Trace,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub description_url: Url,
    pub period: time::Duration,
    pub proxy: Option<ProxyAddress>,
    pub allow_path: Option<String>,
    pub broadcast_iface: Option<String>,
    pub verbose: log::LevelFilter,
    pub wait: Option<time::Duration>,
    pub connect_timeout: time::Duration,
    pub proxy_timeout: time::Duration,
    pub stream_timeout: time::Duration,
    pub name_override: Option<NameOverride>,
}

impl TryFrom<Settings> for Config {
    type Error = anyhow::Error;

    fn try_from(settings: Settings) -> Result<Self> {
        let verbose = settings.log_level();
        let Settings {
            description_url,
            period,
            proxy,
            allow_path,
            verbose: _,
            iface: broadcast_iface,
            wait,
            connect_timeout,
            proxy_timeout,
            stream_timeout,
            name,
            name_suffix,
        } = settings;

        let description_url = description_url
            .ok_or(anyhow!("Missing description URL"))
            .and_then(|s| Url::parse(&s).context("Bad description URL."))?;

        let proxy: Option<ProxyAddress> = proxy
            .as_deref()
            .map(str::parse)
            .transpose()
            .context("Bad proxy address")?;

        let period = time::Duration::from_secs(period.unwrap_or(895));
        if period.is_zero() {
            return Err(anyhow!("'period' must be at least 1 second"));
        }

        // Default: 30 seconds retry interval when waiting
        let wait = wait.map(time::Duration::from_secs);

        // Default: 2 seconds HTTP connect timeout
        let connect_timeout = connect_timeout
            .map(time::Duration::from_secs)
            .unwrap_or(time::Duration::from_secs(2));

        // Default: 10 seconds TCP proxy connect timeout
        let proxy_timeout = proxy_timeout
            .map(time::Duration::from_secs)
            .unwrap_or(time::Duration::from_secs(10));

        // Default: 300 seconds (5 minutes) TCP stream read/write timeout
        let stream_timeout = stream_timeout
            .map(time::Duration::from_secs)
            .unwrap_or(time::Duration::from_secs(300));

        let name_override = match (name, name_suffix) {
            (Some(_), Some(_)) => return Err(anyhow!("'name' and 'name_suffix' cannot be used together")),
            (Some(name), None) => Some(NameOverride::Replace(name)),
            (None, Some(suffix)) => Some(NameOverride::Suffix(suffix)),
            (None, None) => None,
        };

        if let Some(NameOverride::Replace(text) | NameOverride::Suffix(text)) = &name_override {
            if text.trim().is_empty() {
                return Err(anyhow!("'name' / 'name_suffix' cannot be empty"));
            }
            // The name lives in the device description, which clients only fetch through us in proxy mode
            if proxy.is_none() {
                return Err(anyhow!("'name' / 'name_suffix' require proxy mode ('proxy' / -p)"));
            }
        }

        if let Some(prefix) = &allow_path {
            if !prefix.starts_with('/') {
                return Err(anyhow!("'allow_path' must start with '/'"));
            }
            if proxy.is_none() {
                return Err(anyhow!("'allow_path' requires proxy mode ('proxy' / -p)"));
            }
            // Otherwise we would refuse our own requests as well
            if !description_url.path().starts_with(prefix.as_str()) {
                return Err(anyhow!("'allow_path' does not cover the description URL"));
            }
        }

        Ok(Config {
            description_url,
            proxy,
            allow_path,
            period,
            broadcast_iface,
            verbose,
            wait,
            connect_timeout,
            proxy_timeout,
            stream_timeout,
            name_override,
        })
    }
}

pub fn sockaddrs_from_url(url: &Url) -> Result<Vec<SocketAddr>> {
    let host = url
        .host()
        .ok_or_else(|| anyhow!("URL has no host: {}", url))?;

    let port: u16 = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("URL has no port and unknown scheme: {}", url))?;

    let address = format!("{}:{}", host, port);

    let addresses: Vec<SocketAddr> = address
        .to_socket_addrs()
        .with_context(|| format!("Couldn't resolve or build socket address from URL: {}", url))?
        .collect();

    let mut addresses = addresses;
    // Prefer IPv4 for hostnames that resolve to both families. This is useful
    // for local services whose IPv6 result is only a link-local adapter address.
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses.dedup();

    if addresses.is_empty() {
        return Err(anyhow!("No valid socket address resolved for URL: {}", url));
    }

    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config> {
        toml::from_str::<Settings>(text)?.try_into()
    }

    #[test]
    fn fills_in_defaults() {
        let config = parse("description_url = 'http://192.0.2.1/d.xml'").unwrap();
        assert_eq!(config.period.as_secs(), 895);
        assert_eq!(config.connect_timeout.as_secs(), 2);
        assert_eq!(config.verbose, log::LevelFilter::Warn);
        assert_eq!(config.proxy, None);
    }

    #[test]
    fn refuses_bad_settings() {
        let url = "description_url = 'http://192.0.2.1/dlna/d.xml'\n";
        for bad in [
            "period = 0",
            "proxy = 'nonsense'",
            "name = 'TV'",
            "allow_path = '/dlna/'",
            "proxy = 'auto:8096'\nname = ' '",
            "proxy = 'auto:8096'\nname = 'a'\nname_suffix = 'b'",
            "proxy = 'auto:8096'\nallow_path = 'dlna'",
            "proxy = 'auto:8096'\nallow_path = '/other/'",
        ] {
            assert!(parse(&format!("{url}{bad}")).is_err(), "{bad}");
        }
        assert!(parse("period = 10").is_err());
        assert!(parse(&format!("{url}proxy = 'auto:8096'\nallow_path = '/dlna/'")).is_ok());
    }
}
