//! Certificate validation, storage, and retrieval.

use crate::AppState;
use base64::Engine;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StoredCert {
    pub(super) domain: String,
    pub(super) key: String,
    pub(super) cert: String,
    pub(super) ip_address: String,
}

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(super) fn valid_domain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

pub(super) fn certified_key(cert: &[u8], key: &[u8]) -> Result<CertifiedKey, String> {
    let certs = CertificateDer::pem_slice_iter(cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "certificate PEM is invalid".to_string())?;
    if certs.is_empty() {
        return Err("no certificate found in PEM".into());
    }
    let key =
        PrivateKeyDer::from_pem_slice(key).map_err(|_| "private key PEM is invalid".to_string())?;
    let signing = rustls::crypto::ring::sign::any_supported_type(&key)
        .map_err(|_| "private key type is not supported".to_string())?;
    let ck = CertifiedKey::new(certs, signing);
    ck.keys_match()
        .map_err(|_| "private key does not match certificate".to_string())?;
    Ok(ck)
}

pub(super) fn activate(ck: CertifiedKey, domain: String) -> Result<ActiveCert, String> {
    if !valid_domain(&domain) {
        return Err("certificate hostname is invalid or missing".into());
    }
    let der = ck
        .end_entity_cert()
        .map_err(|_| "certificate is missing".to_string())?;
    let expires = cert_not_after(der.as_ref()).ok_or("certificate expiry is missing")?;
    if expires <= now() {
        return Err("certificate is expired".into());
    }
    Ok(ActiveCert {
        key: Arc::new(ck),
        domain,
        expires,
    })
}

pub(super) fn parse_api(bytes: &[u8], ip: Ipv4Addr) -> Result<StoredCert, String> {
    let v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "certificate API reply is not JSON")?;
    let raw = v
        .pointer("/result/certificate")
        .and_then(|c| c.as_str())
        .ok_or("certificate API reply has no certificate")?;
    let cert: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| "certificate payload is not JSON")?;
    let common = cert
        .get("commonName")
        .and_then(|c| c.as_str())
        .ok_or("certificate payload has no commonName")?;
    let suffix = common
        .strip_prefix("*.")
        .ok_or("unexpected certificate commonName")?;
    if !suffix.ends_with(".stremio.rocks") || !valid_domain(suffix) {
        return Err("unexpected certificate commonName".into());
    }
    let decode = |k: &str| -> Result<String, String> {
        let s = cert
            .get("contents")
            .and_then(|c| c.get(k))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("certificate payload has no {}", k))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .map_err(|_| format!("{} is not base64", k))?;
        String::from_utf8(bytes).map_err(|_| format!("{} is not PEM text", k))
    };
    Ok(StoredCert {
        domain: format!("{}.{}", ip.to_string().replace('.', "-"), suffix),
        key: decode("PrivateKey")?,
        cert: decode("Certificate")?,
        ip_address: ip.to_string(),
    })
}

pub(super) fn save_cache(path: &Path, cert: &StoredCert) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(".httpsCert.{:016x}.tmp", rand::random::<u64>()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let result = (|| {
        let data = serde_json::to_vec(cert)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub(super) fn load_cache(path: &Path, ip: Ipv4Addr) -> Option<ActiveCert> {
    let data = std::fs::read(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_err() {
            tracing::warn!("HTTPS: cannot secure cached certificate permissions; ignoring cache");
            return None;
        }
    }
    let s: StoredCert = serde_json::from_slice(&data).ok()?;
    if s.ip_address != ip.to_string()
        || !s
            .domain
            .starts_with(&format!("{}.", ip.to_string().replace('.', "-")))
    {
        return None;
    }
    activate(
        certified_key(s.cert.as_bytes(), s.key.as_bytes()).ok()?,
        s.domain,
    )
    .ok()
}

pub(super) async fn fetch_cert(state: &AppState, ip: Ipv4Addr) -> Result<StoredCert, String> {
    let endpoint = state
        .tls
        .endpoint
        .read()
        .map(|e| e.clone())
        .unwrap_or_else(|_| CERT_ENDPOINT.to_string());
    let resp = state
        .http_no_redirect
        .post(endpoint)
        .json(&serde_json::json!({ "ipAddress": ip.to_string() }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| "certificate API request failed".to_string())?;
    if !resp.status().is_success() {
        return Err(format!(
            "certificate API returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| "certificate API reply unreadable".to_string())?;
    parse_api(&bytes, ip)
}

pub(super) fn load_user(s: &Settings) -> Result<(Vec<u8>, Vec<u8>, ActiveCert), String> {
    if s.cert.is_empty() || s.key.is_empty() {
        return Err("HTTPS_TLS_CERT and HTTPS_TLS_KEY must both be set".into());
    }
    let cert = std::fs::read(&s.cert)
        .map_err(|e| format!("cannot read user certificate: {}", e.kind()))?;
    let key =
        std::fs::read(&s.key).map_err(|e| format!("cannot read user private key: {}", e.kind()))?;
    let ck = certified_key(&cert, &key)?;
    let domain = if !s.hostname.is_empty() {
        s.hostname.clone()
    } else {
        ck.end_entity_cert()
            .ok()
            .and_then(|c| cert_dns_name(c.as_ref()))
            .ok_or("user certificate has no hostname; set HTTPS_TLS_HOSTNAME")?
    };
    let active = activate(ck, domain)?;
    Ok((cert, key, active))
}
