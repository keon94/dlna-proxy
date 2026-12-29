//! The relay behind the `dlna-proxy` command and the `dlna-proxy-tray` app.

pub mod config;
pub mod lan;
mod origin;
pub mod relay;
mod request;
mod ssdp;
mod tcp_proxy;
