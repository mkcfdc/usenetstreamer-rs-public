//! HTTPS listener and certificate renewal lifecycle.

use crate::AppState;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::*;

pub(super) struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct ClearOnExit(Arc<TlsState>);
impl Drop for ClearOnExit {
    fn drop(&mut self) {
        self.0.set_listening(None);
        self.0.set_cert(None);
    }
}

pub(super) async fn maintain(state: Arc<AppState>, s: Settings, cache: PathBuf) {
    if !s.cert.is_empty() || !s.key.is_empty() {
        let mut last: Option<(String, String)> = None;
        let mut last_error = String::new();
        loop {
            match load_user(&s) {
                Ok((cert, key, active)) => {
                    let fingerprint = crate::cache::md5_hex(&format!(
                        "{}{}",
                        String::from_utf8_lossy(&cert),
                        String::from_utf8_lossy(&key)
                    ));
                    if last.as_ref().map(|x| &x.0) != Some(&fingerprint) {
                        tracing::info!(
                            "HTTPS: using user-supplied certificate for {}",
                            active.domain
                        );
                        last = Some((fingerprint, String::new()));
                        state.tls.set_cert(Some(active));
                    }
                    last_error.clear();
                }
                Err(e) => {
                    if last_error != e {
                        tracing::warn!("HTTPS: {}", e);
                        last_error = e;
                    }
                    state.tls.set_cert(None);
                    last = None;
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }

    if s.ip_invalid {
        tracing::warn!("HTTPS: HTTPS_IP must be an IPv4 address");
        return;
    }
    let Some(ip) = s.ip else {
        tracing::warn!("HTTPS: cannot determine local IPv4 address; set HTTPS_IP");
        return;
    };
    if let Some(cached) = load_cache(&cache, ip) {
        tracing::info!("HTTPS: loaded cached certificate for {}", cached.domain);
        state.tls.set_cert(Some(cached));
    }
    loop {
        let due = state
            .tls
            .active
            .read()
            .ok()
            .and_then(|a| a.as_ref().map(|a| a.expires - now() <= RENEW_BEFORE))
            .unwrap_or(true);
        if due {
            let result = async {
                let stored = fetch_cert(&state, ip).await?;
                let ck = certified_key(stored.cert.as_bytes(), stored.key.as_bytes())?;
                let active = activate(ck, stored.domain.clone())?;
                Ok::<_, String>((stored, active))
            }
            .await;
            match result {
                Ok((stored, active)) => {
                    if let Err(e) = save_cache(&cache, &stored) {
                        tracing::warn!("HTTPS: could not cache certificate: {}", e.kind());
                    }
                    tracing::info!("HTTPS: obtained certificate for {}", active.domain);
                    state.tls.set_cert(Some(active));
                }
                Err(e) => {
                    tracing::warn!("HTTPS: {} ; retrying later", e);
                    tokio::time::sleep(Duration::from_secs(15 * 60)).await;
                    continue;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
}

pub(super) async fn run_listener(
    state: Arc<AppState>,
    router: axum::Router,
    s: Settings,
    cache: PathBuf,
) {
    let _clear = ClearOnExit(state.tls.clone());
    if s.disabled {
        tracing::info!("HTTPS: listener disabled");
        return;
    }
    let Some(port) = s.port else {
        tracing::warn!("HTTPS: HTTPS_PORT is invalid; listener not started");
        return;
    };
    if port == 0 || port == state.cfg.port() {
        tracing::warn!("HTTPS: HTTPS_PORT is zero or equals the HTTP port; listener not started");
        return;
    }
    let listener =
        match tokio::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("HTTPS: cannot bind port {}: {}", port, e.kind());
                return;
            }
        };
    let actual = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = match rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
    {
        Ok(b) => b,
        Err(_) => {
            tracing::warn!("HTTPS: cannot initialize TLS");
            return;
        }
    };
    let mut config = builder
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Resolver(state.tls.clone())));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    state.tls.set_listening(Some(actual));
    tracing::info!("HTTPS: listening on port {}", actual);
    let _maintenance = Task(tokio::spawn(maintain(state.clone(), s, cache)));

    loop {
        let (tcp, peer): (_, SocketAddr) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let tls = state.tls.clone();
        let router = router.clone().layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut()
                    .insert(axum::extract::ConnectInfo(peer));
                req.extensions_mut().insert(SecureTransport);
                next.run(req).await
            },
        ));
        tokio::spawn(async move {
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(15), acceptor.accept(tcp)).await
            else {
                return;
            };
            let io = hyper_util::rt::TokioIo::new(stream);
            let service = hyper_util::service::TowerToHyperService::new(router);
            let builder =
                hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
            let connection = builder.serve_connection(io, service);
            tokio::pin!(connection);
            // Close existing connections if HTTPS is disabled or reconfigured.
            let monitor = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if tls.listening.read().map(|p| *p).unwrap_or(None) != Some(actual) {
                        break;
                    }
                }
            };
            tokio::select! {
                _ = &mut connection => {},
                _ = monitor => {},
            }
        });
    }
}

/// Start HTTPS and apply changes made through the configuration page.
pub fn spawn(state: Arc<AppState>, router: axum::Router, cache_dir: PathBuf) {
    tokio::spawn(async move {
        let cache = cache_dir.join("httpsCert.json");
        let mut previous: Option<Settings> = None;
        let mut task: Option<Task> = None;
        loop {
            let current = Settings::read(&state);
            if previous.as_ref() != Some(&current) {
                if let Some(mut t) = task.take() {
                    t.0.abort();
                    // Wait until the old listener releases its port.
                    let _ = (&mut t.0).await;
                }
                previous = Some(current.clone());
                task = Some(Task(tokio::spawn(run_listener(
                    state.clone(),
                    router.clone(),
                    current,
                    cache.clone(),
                ))));
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}
