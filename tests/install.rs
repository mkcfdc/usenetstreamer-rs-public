use std::net::SocketAddr;
use std::sync::Arc;
use usenetstreamer_rs::db::Db;
use usenetstreamer_rs::http::build_router;
use usenetstreamer_rs::AppState;

#[tokio::test]
async fn configure_renders_install_links_only_for_lan_and_keeps_api_masked() {
    let tmp = std::env::temp_dir().join(format!(
        "usenetstreamer_install_test_{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let db = Arc::new(Db::open(&tmp).unwrap());
    let secret = "INSTALL_TEST_SECRET_123";
    db.update_setting("ADDON_SHARED_SECRET", secret).unwrap();
    db.update_setting("ADDON_BASE_URL", "http://192.0.2.1:9999")
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = build_router(Arc::new(AppState::new(db.clone())));
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();

    for host in [
        "192.168.1.10:7001",
        "192.168.1.10:7000",
        "[::1]:7001",
        "example-host:7001",
    ] {
        let resp = client
            .get(format!("{}/configure", base))
            .header("Host", host)
            .header("Origin", "https://example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_eq!(resp.headers()["referrer-policy"], "no-referrer");
        assert!(resp.headers().get("access-control-allow-origin").is_none());
        let page = resp.text().await.unwrap();
        assert!(page.contains(&format!(
            "href=\"stremio://{}/{}/manifest.json\"",
            host, secret
        )));
        assert!(page.contains("Install in Stremio"));
        assert!(page.contains("Copy link"));
        assert!(page.contains(&format!(
            "data-url=\"http://{}/{}/manifest.json\"",
            host, secret
        )));
        let prefix = "href=\"https://web.stremio.com/#/addons?addon=";
        let encoded = page
            .split(prefix)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let decoded = percent_encoding::percent_decode_str(encoded)
            .decode_utf8()
            .unwrap();
        assert_eq!(decoded, format!("http://{}/{}/manifest.json", host, secret));
        assert!(!page.contains("192.0.2.1"));
    }

    let bad = client
        .get(format!("{}/configure", base))
        .header("Host", "example.com/evil")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!bad.contains(secret));

    let api = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!api.contains(secret));

    db.update_setting("ADDON_SHARED_SECRET", "special/<&\"")
        .unwrap();
    let page = client
        .get(format!("{}/configure", base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("/special%2F%3C%26%22/manifest.json"));

    db.update_setting("ADDON_SHARED_SECRET", "").unwrap();
    let page = client
        .get(format!("{}/configure", base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!page.contains("id=\"install-stremio\""));
    assert!(page.contains("Configure ADDON_SHARED_SECRET"));
    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test]
async fn configure_rejects_unknown_peer() {
    let tmp = std::env::temp_dir().join(format!(
        "usenetstreamer_install_unknown_{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let db = Arc::new(Db::open(&tmp).unwrap());
    db.update_setting("ADDON_SHARED_SECRET", "INSTALL_TEST_SECRET_456")
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = build_router(Arc::new(AppState::new(db)));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let resp = reqwest::get(format!("{}/configure", base)).await.unwrap();
    assert_eq!(resp.status(), 403);
    assert!(!resp
        .text()
        .await
        .unwrap()
        .contains("INSTALL_TEST_SECRET_456"));
    let _ = std::fs::remove_file(&tmp);
}
