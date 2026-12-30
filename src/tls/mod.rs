//! HTTPS listener with automatically renewed Stremio-issued certificates
//! or a user-supplied certificate and private key.

use crate::AppState;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, RwLock};

const CERT_ENDPOINT: &str = "https://api.strem.io/api/certificateGet";
const RENEW_BEFORE: i64 = 14 * 86400;

#[derive(Clone, Copy, Debug)]
pub struct SecureTransport;

#[derive(Clone)]
struct ActiveCert {
    key: Arc<CertifiedKey>,
    domain: String,
    expires: i64,
}

pub struct TlsState {
    active: RwLock<Option<ActiveCert>>,
    listening: RwLock<Option<u16>>,
    endpoint: RwLock<String>,
}

impl Default for TlsState {
    fn default() -> Self {
        Self {
            active: RwLock::new(None),
            listening: RwLock::new(None),
            endpoint: RwLock::new(CERT_ENDPOINT.to_string()),
        }
    }
}

impl TlsState {
    /// HTTPS authority only when the listener is running and has a valid certificate.
    pub fn authority(&self) -> Option<String> {
        let port = (*self.listening.read().ok()?)?;
        let a = self.active.read().ok()?;
        let a = a.as_ref()?;
        if a.expires <= now() {
            return None;
        }
        Some(if port == 443 {
            a.domain.clone()
        } else {
            format!("{}:{}", a.domain, port)
        })
    }

    pub fn base_url(&self) -> Option<String> {
        self.authority().map(|a| format!("https://{}", a))
    }

    #[doc(hidden)]
    pub fn set_certificate_endpoint(&self, endpoint: &str) {
        if let Ok(mut e) = self.endpoint.write() {
            *e = endpoint.to_string();
        }
    }

    fn set_cert(&self, cert: Option<ActiveCert>) {
        if let Ok(mut a) = self.active.write() {
            *a = cert;
        }
    }

    fn set_listening(&self, port: Option<u16>) {
        if let Ok(mut p) = self.listening.write() {
            *p = port;
        }
    }
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TlsResolver")
    }
}

struct Resolver(Arc<TlsState>);

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.active.read().ok()?.as_ref().map(|a| a.key.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Settings {
    disabled: bool,
    port: Option<u16>,
    cert: String,
    key: String,
    hostname: String,
    ip: Option<Ipv4Addr>,
    ip_invalid: bool,
}

fn truthy(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

impl Settings {
    fn read(state: &AppState) -> Self {
        let get = |k: &str, d: &str| {
            state
                .db
                .get_or_set_setting(k, d, "HTTPS configuration")
                .trim()
                .to_string()
        };
        let configured_ip = get("HTTPS_IP", "");
        let (ip, ip_invalid) = if configured_ip.is_empty() {
            (detect_ip(&state.cfg.addon_base_url()), false)
        } else {
            let ip = configured_ip.parse::<Ipv4Addr>().ok();
            (ip, ip.is_none())
        };
        Self {
            disabled: truthy(&get("HTTPS_DISABLED", "false")),
            port: get("HTTPS_PORT", "7443").parse::<u16>().ok(),
            cert: get("HTTPS_TLS_CERT", ""),
            key: get("HTTPS_TLS_KEY", ""),
            hostname: get("HTTPS_TLS_HOSTNAME", ""),
            ip,
            ip_invalid,
        }
    }
}

pub fn detect_ip(base: &str) -> Option<Ipv4Addr> {
    if let Ok(u) = url::Url::parse(base) {
        if let Some(url::Host::Ipv4(ip)) = u.host() {
            if !ip.is_loopback() && !ip.is_unspecified() {
                return Some(ip);
            }
        }
    }
    // Connecting a UDP socket selects the local interface without sending a packet.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

mod certificates;
mod der;
mod listener;

use certificates::activate;
use certificates::certified_key;
use certificates::fetch_cert;
use certificates::load_cache;
use certificates::load_user;
use certificates::now;
use certificates::save_cache;
use der::cert_dns_name;
use der::cert_not_after;
pub use listener::spawn;
