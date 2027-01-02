//! LAN-only configuration page, access checks, and installation links.

use crate::AppState;
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
};
use std::sync::Arc;

pub(super) const CONFIGURE_HTML: &str = include_str!("../../../assets/configure.html");

pub(super) const CONFIG_KEYS: &[(&str, bool)] = &[
    ("ADDON_BASE_URL", false),
    ("ADDON_SHARED_SECRET", true),
    ("REDIS_URL", false),
    ("INDEXING_METHOD", false),
    ("PROWLARR_URL", false),
    ("PROWLARR_API_KEY", true),
    ("NZBHYDRA_URL", false),
    ("NZBHYDRA_API_KEY", true),
    ("NZB_CHECK_URL", false),
    ("NZB_CHECK_API_KEY", true),
    ("OFFICIAL_SERVER_COMPAT", false),
    ("HIDE_DISC_RELEASES", false),
    ("HTTPS_PORT", false),
    ("HTTPS_DISABLED", false),
    ("HTTPS_TLS_CERT", false),
    ("HTTPS_TLS_KEY", false),
    ("HTTPS_TLS_HOSTNAME", false),
    ("HTTPS_IP", false),
    ("ADDON_ID", false),
    ("ADDON_NAME", false),
    ("STREMIO_SERVER_URL", false),
    ("STREMIO_SERVER_PUBLIC_URL", false),
    ("HDR10_SERVER_URL", false),
    ("PLAYBACK_MODE", false),
    ("INDEXER_API_DAILY_LIMITS", false),
    ("INDEXER_API_USER_RESERVE", false),
    ("BACKGROUND_NZB_DAILY_LIMIT", false),
    ("BACKGROUND_NZB_DAILY_LIMITS", false),
    ("BACKGROUND_INDEXER_LIMIT_PERCENT", false),
];

pub(crate) fn is_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                // Tailscale shared address space.
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_ip(std::net::IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

pub(crate) fn valid_host(host: &str) -> bool {
    let port = if let Some(rest) = host.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        }
    } else {
        let (name, port) = match host.split_once(':') {
            Some((n, p)) => (n, Some(p)),
            None => (host, None),
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_')
        {
            return false;
        }
        port
    };
    match port {
        Some(p) => {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n > 0)
        }
        None => true,
    }
}

pub(super) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub(super) fn install_section(host: &str, secret: &str) -> String {
    install_links(host, secret, "http")
}

pub(super) fn install_links(host: &str, secret: &str, scheme: &str) -> String {
    if secret.is_empty() {
        return "<p class=\"sub\">Configure ADDON_SHARED_SECRET to get an install link.</p>".into();
    }
    if !valid_host(host) {
        return "<p class=\"sub\">Install links are unavailable because the request Host is missing or invalid.</p>".into();
    }
    let mut path_secret = String::new();
    for b in secret.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'~')
            || (b == b'.' && secret != "." && secret != "..")
        {
            path_secret.push(char::from(b));
        } else {
            path_secret.push_str(&format!("%{:02X}", b));
        }
    }
    let stremio = format!("stremio://{}/{}/manifest.json", host, path_secret);
    let http = format!("{}://{}/{}/manifest.json", scheme, host, path_secret);
    let web = format!(
        "https://web.stremio.com/#/addons?addon={}",
        percent_encoding::utf8_percent_encode(&http, percent_encoding::NON_ALPHANUMERIC)
    );
    format!(
        "<div class=\"chips\" style=\"margin-bottom:0\">\
<a class=\"btn install-link\" id=\"install-stremio\" href=\"{}\" rel=\"noreferrer\">Install in Stremio</a>\
<button type=\"button\" class=\"btn sec\" id=\"copy-install-link\" data-url=\"{}\">Copy link</button>\
<a class=\"btn sec install-link\" id=\"install-stremio-web\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">Open in Stremio Web</a>\
</div><div id=\"copy-install-msg\" class=\"msg\" aria-live=\"polite\"></div>",
        escape_html(&stremio),
        escape_html(&http),
        escape_html(&web)
    )
}

pub async fn configure_page(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    let peer = ext
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0)
        .or_else(|| {
            ext.get::<axum::extract::connect_info::MockConnectInfo<std::net::SocketAddr>>()
                .map(|c| c.0)
        });
    let secure_headers = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    if !peer.is_some_and(|p| is_lan_ip(p.ip())) {
        return (
            StatusCode::FORBIDDEN,
            secure_headers,
            "The configuration page is only available on the local network.",
        )
            .into_response();
    }
    let host = match headers.get(header::HOST) {
        Some(h) => h.to_str().unwrap_or(""),
        None => uri.authority().map(|a| a.as_str()).unwrap_or(""),
    };
    let secret = state.cfg.addon_shared_secret();
    let origin = crate::http::external_origin(&ext, &uri, &headers);
    let proxied_https = origin.as_ref().is_some_and(|o| o.forwarded_https);
    let secure = origin.as_ref().is_some_and(|o| o.scheme == "https")
        || ext.get::<crate::tls::SecureTransport>().is_some();
    let http_host = if secure {
        let base = state.cfg.addon_base_url();
        match url::Url::parse(&base) {
            Ok(u) if u.scheme() == "http" => {
                let h = match u.host() {
                    Some(url::Host::Ipv6(ip)) => format!("[{}]", ip),
                    Some(h) => h.to_string(),
                    None => String::new(),
                };
                match u.port() {
                    Some(p) => format!("{}:{}", h, p),
                    None => h,
                }
            }
            _ => crate::tls::detect_ip(&base)
                .map(|ip| format!("{}:{}", ip, state.cfg.port()))
                .unwrap_or_default(),
        }
    } else {
        host.to_string()
    };
    let preferred_https = if proxied_https {
        origin.as_ref().map(|o| o.host.clone())
    } else {
        state.tls.authority()
    };
    let section = if let Some(https) = preferred_https.filter(|_| !secret.is_empty()) {
        let primary = install_links(&https, &secret, "https");
        let mut secondary = install_section(&http_host, &secret);
        for id in [
            r#"id="install-stremio-web""#,
            r#"id="install-stremio""#,
            r#"id="copy-install-link""#,
            r#"id="copy-install-msg""#,
        ] {
            secondary = secondary.replace(id, &format!("id=\"http-{}", &id[4..]));
        }
        format!(
            r#"<p class="sub">HTTPS is active. <a href="https://{}/configure" rel="noreferrer">Open this configuration page over HTTPS</a>.</p>{}<details style="margin-top:14px"><summary>HTTP fallback</summary><div style="margin-top:10px">{}</div></details>"#,
            escape_html(&https),
            primary,
            secondary
        )
    } else {
        format!(
            r#"<p class="sub">HTTPS is disabled or not ready; using HTTP. Reload this page after HTTPS starts.</p>{}"#,
            install_section(&http_host, &secret)
        )
    };
    let page = CONFIGURE_HTML.replace("<!--INSTALL_SECTION-->", &section);
    (secure_headers, Html(page)).into_response()
}
