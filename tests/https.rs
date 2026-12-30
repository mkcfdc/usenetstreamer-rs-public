use axum::{routing::post, Json, Router};
use base64::Engine;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use usenetstreamer_rs::{db::Db, http::build_router, AppState};

fn cert(dir: &Path, name: &str, host: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let c = dir.join(format!("{}.crt", name));
    let k = dir.join(format!("{}.key", name));
    let out = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "60", "-subj",
        ])
        .arg(format!("/CN={}", host))
        .arg("-keyout")
        .arg(&k)
        .arg("-out")
        .arg(&c)
        .args(["-addext", "basicConstraints=critical,CA:FALSE"])
        .arg("-addext")
        .arg(format!("subjectAltName=DNS:{}", host))
        .output()
        .unwrap();
    assert!(out.status.success());
    (c, k)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn wait_for(state: &AppState, suffix: Option<&str>) {
    for _ in 0..100 {
        let a = state.tls.authority();
        match suffix {
            Some(s) if a.as_deref().is_some_and(|a| a.starts_with(s)) => return,
            None if a.is_none() => return,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    panic!("HTTPS state did not become {:?}", suffix);
}

#[tokio::test]
async fn https_certificate_cache_override_disable_and_manifest() {
    let dir = std::env::temp_dir().join(format!("usenet-https-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let host = "127-0-0-1.test.stremio.rocks";
    let (c, k) = cert(&dir, "auto", host);
    let (uc, uk) = cert(&dir, "user", "custom.example");
    let enc =
        |p: &Path| base64::engine::general_purpose::STANDARD.encode(std::fs::read(p).unwrap());
    let inner = json!({
        "commonName": "*.test.stremio.rocks",
        "contents": {"Certificate": enc(&c), "PrivateKey": enc(&k)}
    });
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let mock = Router::new().route(
        "/cert",
        post(move |Json(body): Json<Value>| {
            let inner = inner.clone();
            let h = h.clone();
            async move {
                assert_eq!(body["ipAddress"], "127.0.0.1");
                h.fetch_add(1, Ordering::SeqCst);
                Json(json!({"result":{"certificate":inner.to_string()}}))
            }
        }),
    );
    let ml = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}/cert", ml.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(ml, mock).await.unwrap() });

    let db = Arc::new(Db::open(&dir.join("db.sqlite")).unwrap());
    let http_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_l.local_addr().unwrap();
    let https_port = free_port();
    db.update_setting("PORT", &http_addr.port().to_string())
        .unwrap();
    db.update_setting("HTTPS_PORT", &https_port.to_string())
        .unwrap();
    db.update_setting("HTTPS_IP", "127.0.0.1").unwrap();
    db.update_setting("ADDON_SHARED_SECRET", "HTTPS_TEST_SECRET")
        .unwrap();
    db.update_setting("ADDON_BASE_URL", &format!("http://{}", http_addr))
        .unwrap();
    db.update_setting("ADDON_ID", "com.usenet.streamer.second")
        .unwrap();
    db.update_setting("ADDON_NAME", "UsenetStreamer (Rust)")
        .unwrap();

    let state = Arc::new(AppState::new(db.clone()));
    state.tls.set_certificate_endpoint(&mock_url);
    let app = build_router(state.clone());
    tokio::spawn({
        let app = app.clone();
        async move {
            axum::serve(
                http_l,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        }
    });
    usenetstreamer_rs::tls::spawn(state.clone(), app, dir.clone());
    wait_for(&state, Some(host)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("httpsCert.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let client = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(&c).unwrap()).unwrap())
        .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(&uc).unwrap()).unwrap())
        .resolve(host, SocketAddr::from(([127, 0, 0, 1], https_port)))
        .resolve(
            "custom.example",
            SocketAddr::from(([127, 0, 0, 1], https_port)),
        )
        .no_proxy()
        .build()
        .unwrap();
    let authority = format!("{}:{}", host, https_port);
    let m: Value = client
        .get(format!(
            "https://{}/HTTPS_TEST_SECRET/manifest.json",
            authority
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(m["id"], "com.usenet.streamer.second");
    assert_eq!(m["name"], "UsenetStreamer (Rust)");
    assert_eq!(m["logo"], format!("https://{}/assets/icon.png", authority));

    let http_m: Value = client
        .get(format!(
            "http://{}/HTTPS_TEST_SECRET/manifest.json",
            http_addr
        ))
        .header("Host", "192.168.1.10:7001")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(http_m["logo"], "http://192.168.1.10:7001/assets/icon.png");

    let resp = client
        .get(format!("https://{}/configure", authority))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let page = resp.text().await.unwrap();
    assert!(page.contains(&format!(
        "id=\"install-stremio\" href=\"stremio://{}/HTTPS_TEST_SECRET/manifest.json\"",
        authority
    )));
    assert!(page.contains(&format!(
        "id=\"copy-install-link\" data-url=\"https://{}/HTTPS_TEST_SECRET/manifest.json\"",
        authority
    )));
    assert!(page.contains(&format!(
        "id=\"http-copy-install-link\" data-url=\"http://{}/HTTPS_TEST_SECRET/manifest.json\"",
        http_addr
    )));

    // Changing the listening port reuses the cached certificate.
    db.update_setting("HTTPS_DISABLED", "true").unwrap();
    wait_for(&state, None).await;
    let page = client
        .get(format!("http://{}/configure", http_addr))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains(&format!(
        "id=\"copy-install-link\" data-url=\"http://{}/HTTPS_TEST_SECRET/manifest.json\"",
        http_addr
    )));
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", https_port))
        .await
        .is_err());

    db.update_setting("HTTPS_DISABLED", "false").unwrap();
    wait_for(&state, Some(host)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    db.update_setting("HTTPS_TLS_CERT", uc.to_str().unwrap())
        .unwrap();
    db.update_setting("HTTPS_TLS_KEY", uk.to_str().unwrap())
        .unwrap();
    wait_for(&state, Some("custom.example")).await;
    let m: Value = client
        .get(format!(
            "https://custom.example:{}/HTTPS_TEST_SECRET/manifest.json",
            https_port
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        m["logo"],
        format!("https://custom.example:{}/assets/icon.png", https_port)
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
