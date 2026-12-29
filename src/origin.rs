//! The remote server: how to recognise its URLs, and how to talk TLS to it.

use std::{net::SocketAddr, sync::Arc};

use anyhow::{anyhow, Context, Result};
use reqwest::Url;
use tokio_rustls::rustls::{
    crypto::ring, pki_types::ServerName, ClientConfig, RootCertStore,
};
use tokio_rustls::TlsConnector;

/// TLS settings for connections to the remote server.
/// Uses the bundled Mozilla root certificates, so it also works in an image without a CA store.
// rustls marks ring as deprecated because it lacks post-quantum algorithms. We keep it because it
// cross-compiles to all our targets, which aws-lc-rs makes much harder.
#[allow(deprecated)]
pub fn tls_client_config() -> Result<ClientConfig> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    Ok(
        ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .context("Failed to set up TLS")?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// What is needed to reach an `https://` origin.
#[derive(Clone)]
pub struct HttpsOrigin {
    pub connector: TlsConnector,
    pub server_name: ServerName<'static>,
    /// Value for the `Host` header. Clients send our own address, which a
    /// name-based HTTPS server would not recognise.
    pub host_header: String,
}

pub struct Origin {
    /// Prefixes to replace with the proxy's address in response bodies, longest first.
    pub url_bases: Vec<String>,
    /// Set when the origin is reached over HTTPS.
    pub https: Option<HttpsOrigin>,
}

impl Origin {
    pub fn new(url: &Url, resolved_addr: SocketAddr, mut tls: ClientConfig) -> Result<Self> {
        if url.scheme() != "https" {
            return Ok(Origin {
                url_bases: vec![format!("http://{resolved_addr}")],
                https: None,
            });
        }

        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("URL has no host: {}", url))?;

        // Servers behind a TLS-terminating reverse proxy often announce themselves with
        // http:// links, so both schemes lead back to us.
        let (url_bases, host_header) = match url.port() {
            Some(port) => (
                vec![
                    format!("https://{host}:{port}"),
                    format!("http://{host}:{port}"),
                ],
                format!("{host}:{port}"),
            ),
            None => (
                vec![
                    format!("https://{host}:443"),
                    format!("http://{host}:80"),
                    format!("https://{host}"),
                    format!("http://{host}"),
                ],
                host.to_string(),
            ),
        };

        // IPv6 hosts are bracketed in URLs but not in certificates
        let server_name = ServerName::try_from(host.trim_matches(['[', ']']).to_string())
            .with_context(|| format!("Not a valid TLS server name: {host}"))?;

        // We relay HTTP/1.1 only
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Origin {
            url_bases,
            https: Some(HttpsOrigin {
                connector: TlsConnector::from(Arc::new(tls)),
                server_name,
                host_header,
            }),
        })
    }
}

/// Replace `base` (scheme, host and optional port) with `replacement`, but only where the
/// address ends there: `http://host` must not match `http://host:81` or `http://host.example`.
pub fn replace_url_base(body: &str, base: &str, replacement: &str) -> String {
    let mut result = String::with_capacity(body.len());
    let mut rest = body;

    while let Some(start) = rest.find(base) {
        let end = start + base.len();
        let continues = rest[end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-'));

        result.push_str(&rest[..start]);
        result.push_str(if continues { base } else { replacement });
        rest = &rest[end..];
    }

    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROXY: &str = "http://192.0.2.50:8096";

    fn origin(url: &str) -> Origin {
        Origin::new(
            &Url::parse(url).unwrap(),
            "198.51.100.7:443".parse().unwrap(),
            tls_client_config().unwrap(),
        )
        .unwrap()
    }

    fn rewrite(origin: &Origin, body: &str) -> String {
        origin
            .url_bases
            .iter()
            .fold(body.to_string(), |body, base| {
                replace_url_base(&body, base, PROXY)
            })
    }

    #[test]
    fn http_origin_uses_resolved_address_and_no_tls() {
        let origin = origin("http://media.example:8096/desc.xml");
        assert!(origin.https.is_none());
        assert_eq!(origin.url_bases, ["http://198.51.100.7:443"]);
    }

    #[test]
    fn https_origin_rewrites_every_form_of_its_address() {
        let origin = origin("https://media.example/dlna/desc.xml");
        for form in [
            "https://media.example/a",
            "http://media.example/a",
            "https://media.example:443/a",
            "http://media.example:80/a",
        ] {
            assert_eq!(rewrite(&origin, form), format!("{PROXY}/a"), "{form}");
        }
        assert_eq!(origin.https.unwrap().host_header, "media.example");
    }

    #[test]
    fn https_origin_keeps_custom_port() {
        let origin = origin("https://media.example:8920/desc.xml");
        assert_eq!(rewrite(&origin, "https://media.example:8920/a"), format!("{PROXY}/a"));
        assert_eq!(origin.https.unwrap().host_header, "media.example:8920");
    }

    #[test]
    fn https_origin_leaves_other_addresses_alone() {
        let origin = origin("https://media.example/desc.xml");
        for other in [
            "https://media.example:8443/a",
            "https://media.example.net/a",
            "https://other.example/a",
        ] {
            assert_eq!(rewrite(&origin, other), other);
        }
    }

    #[test]
    fn https_origin_accepts_ip_addresses() {
        assert!(origin("https://192.0.2.1/desc.xml").https.is_some());
        assert!(origin("https://[2001:db8::1]/desc.xml").https.is_some());
    }

    #[test]
    fn url_base_at_end_of_body_is_replaced() {
        assert_eq!(replace_url_base("see http://a", "http://a", PROXY), format!("see {PROXY}"));
    }
}
