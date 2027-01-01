use axum::response::IntoResponse;
use axum::{
    extract::Query,
    http::{header, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use usenetstreamer_rs::db::{Db, NewNntpServer};
use usenetstreamer_rs::http::build_router;
use usenetstreamer_rs::AppState;

const SAMPLE_NZB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
  <file subject="Test.Movie.2024.2160p.WEB-DL.mkv (1/1)" date="1700000000" poster="test@example.com">
    <groups><group>alt.binaries.test</group></groups>
    <segments><segment bytes="1024" number="1">seg1@test</segment></segments>
  </file>
</nzb>"#;

async fn spawn_mock_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{}", addr);
    let base_for_idx = base.clone();

    let app = Router::new()
        .route(
            "/cinemeta/meta/:media_type/:id",
            get(|| async {
                Json(json!({
                    "meta": {
                        "name": "Dune Part Two",
                        "releaseInfo": "2024",
                        "imdb_id": "tt15239678"
                    }
                }))
            }),
        )
        .route(
            "/indexer/api",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let base_url = base_for_idx.clone();
                async move {
                    let key = q.get("apikey").cloned().unwrap_or_default();
                    if key != "SECRET_INDEXER_KEY_999" {
                        return (StatusCode::UNAUTHORIZED, "bad key").into_response_str();
                    }
                    let body = json!({
                        "channel": {
                            "item": [
                                {
                                    "title": "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H.264-GRP",
                                    "guid": "https://mock.idx/details/guid-1080",
                                    "link": format!("{}/download/1080.nzb?apikey=SECRET_INDEXER_KEY_999", base_url),
                                    "pubDate": "Mon, 28 Dec 2026 10:00:00 GMT",
                                    "enclosure": { "@attributes": { "length": "5368709120" } },
                                    "grabs": 120
                                },
                                {
                                    "title": "Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.TrueHD.Atmos.HEVC-GRP",
                                    "guid": "https://mock.idx/details/guid-4k",
                                    "link": format!("{}/download/4k.nzb?apikey=SECRET_INDEXER_KEY_999", base_url),
                                    "pubDate": "Tue, 29 Dec 2026 10:00:00 GMT",
                                    "enclosure": { "@attributes": { "length": "42949672960" } },
                                    "grabs": 350
                                },
                                {
                                    "title": "Dune.Part.Two.2024.720p.WEB-DL.H.264-BROKEN",
                                    "guid": "https://mock.idx/details/guid-broken",
                                    "link": format!("{}/download/broken.nzb?apikey=SECRET_INDEXER_KEY_999", base_url),
                                    "pubDate": "Sun, 27 Dec 2026 10:00:00 GMT",
                                    "enclosure": { "@attributes": { "length": "2147483648" } }
                                }
                            ]
                        }
                    });
                    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
                }
            }),
        )
        .route(
            "/download/:file",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("apikey").map(String::as_str) != Some("SECRET_INDEXER_KEY_999") {
                    return (StatusCode::UNAUTHORIZED, [(header::CONTENT_TYPE, "text/plain")], "bad key");
                }
                (StatusCode::OK, [(header::CONTENT_TYPE, "application/x-nzb")], SAMPLE_NZB)
            }),
        )
        .route(
            "/nzbcheck/status/search",
            post(|| async {
                Json(json!({
                    "data": {
                        "mockidx:guid-4k": { "is_complete": true },
                        "mockidx:guid-1080": { "is_complete": true },
                        "mockidx:guid-broken": { "is_complete": false }
                    }
                }))
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    base
}

trait IntoTextResp {
    fn into_response_str(self) -> axum::response::Response;
}
impl IntoTextResp for (StatusCode, &'static str) {
    fn into_response_str(self) -> axum::response::Response {
        axum::response::IntoResponse::into_response(self)
    }
}
impl IntoTextResp for (StatusCode, String) {
    fn into_response_str(self) -> axum::response::Response {
        axum::response::IntoResponse::into_response(self)
    }
}

#[tokio::test]
async fn end_to_end_private_mode_compat_mode_and_masking() {
    let mock_base = spawn_mock_upstream().await;
    let tmp = std::env::temp_dir().join(format!("usenetstreamer_test_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let db = Arc::new(Db::open(&tmp).unwrap());

    // Start addon server
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addon_addr = listener.local_addr().unwrap();
    let addon_base = format!("http://{}", addon_addr);

    let state = Arc::new(AppState::new(db.clone()));
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let client = reqwest::Client::new();

    // 1. Maintenance mode before config is set
    let resp = client
        .get(format!("{}/secret123/manifest.json", addon_base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Configure via DB
    db.update_setting("ADDON_BASE_URL", &addon_base).unwrap();
    db.update_setting("ADDON_SHARED_SECRET", "SUPER_SECRET_ADDON_KEY")
        .unwrap();
    db.update_setting("REDIS_URL", "redis://127.0.0.1:1") // force L1 fallback
        .unwrap();
    db.update_setting("INDEXING_METHOD", "direct").unwrap();
    db.update_setting("CINEMETA_URL", &format!("{}/cinemeta", mock_base))
        .unwrap();
    db.update_setting("NZB_CHECK_URL", &format!("{}/nzbcheck", mock_base))
        .unwrap();
    db.update_setting("NZB_CHECK_API_KEY", "REAL_NZBCHECK_KEY")
        .unwrap();
    db.add_indexer(
        "MockIdx",
        &format!("{}/indexer", mock_base),
        "SECRET_INDEXER_KEY_999",
    )
    .unwrap();
    db.add_nntp_server(&NewNntpServer {
        name: "TestNews".into(),
        host: "news.example.com".into(),
        port: 563,
        username: Some("SECRET_NNTP_USER".into()),
        password: Some("SECRET_NNTP_PASS".into()),
        ssl: 1,
        connection_count: 8,
        priority: 0,
    })
    .unwrap();

    // 2. Manifest check (401 bad key, 200 good key)
    let bad = client
        .get(format!("{}/wrong/manifest.json", addon_base))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let manifest: Value = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/manifest.json",
            addon_base
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["id"], "com.usenet.streamer");

    // 3. Default Private Mode stream response
    let raw_stream_text = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/stream/movie/tt15239678.json",
            addon_base
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // STRICT PRIVACY ASSERTIONS: zero credentials or API keys in response!
    assert!(!raw_stream_text.contains("SECRET_INDEXER_KEY_999"));
    assert!(!raw_stream_text.contains("SECRET_NNTP_USER"));
    assert!(!raw_stream_text.contains("SECRET_NNTP_PASS"));
    assert!(!raw_stream_text.contains("REAL_NZBCHECK_KEY"));

    let stream_json: Value = serde_json::from_str(&raw_stream_text).unwrap();
    let streams = stream_json["streams"].as_array().unwrap();
    // Broken 720p dropped by NZBCheck. The 4K DV release is followed by its HDR10 alternate.
    assert_eq!(streams.len(), 3);
    assert!(streams[0]["name"].as_str().unwrap().contains("4K"));
    assert!(streams[1]["name"]
        .as_str()
        .unwrap()
        .contains("HDR10 (DV removed)"));
    assert_eq!(streams[1]["behaviorHints"]["bingeGroup"], "nzb-4K-HDR10");
    assert_eq!(
        streams[0]["name"].as_str().unwrap().contains('⚡'),
        streams[1]["name"].as_str().unwrap().contains('⚡')
    );
    let hdr_url = url::Url::parse(streams[1]["url"].as_str().unwrap()).unwrap();
    assert_eq!(
        hdr_url
            .query_pairs()
            .find(|(k, _)| k == "mediaURL")
            .unwrap()
            .1,
        streams[0]["url"].as_str().unwrap()
    );
    assert!(streams[2]["name"].as_str().unwrap().contains("1080P"));
    assert!(streams[0].get("servers").is_none());

    let play_url = streams[0]["url"].as_str().unwrap();
    assert!(play_url.starts_with(&format!("{}/play/", addon_base)));
    assert!(streams[0].get("nzbUrl").is_none());
    assert!(streams[0]["behaviorHints"]["filename"].is_string());
    assert!(streams[0]["behaviorHints"]["videoSize"].as_u64().unwrap() > 0);
    let token = play_url.rsplit('/').next().unwrap();
    let nzb_url = format!("{}/nzb/{}.nzb", addon_base, token);

    // Fetch NZB via opaque token proxy
    let nzb_resp = client.get(nzb_url).send().await.unwrap();
    assert_eq!(nzb_resp.status(), StatusCode::OK);
    let nzb_body = nzb_resp.text().await.unwrap();
    assert!(nzb_body.contains("<nzb"));

    // 4. Opt-in Official Server Compatibility Mode
    db.update_setting("OFFICIAL_SERVER_COMPAT", "true").unwrap();
    let compat_json: Value = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/stream/movie/tt15239678.json",
            addon_base
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let compat_servers = compat_json["streams"][0]["servers"].as_array().unwrap();
    assert_eq!(compat_servers.len(), 1);
    assert!(compat_servers[0]
        .as_str()
        .unwrap()
        .starts_with("nntps://SECRET%5FNNTP%5FUSER:SECRET%5FNNTP%5FPASS@news.example.com:563/8"));

    // 5. Config UI Admin API credential masking
    let cfg_text = client
        .get(format!("{}/api/config", addon_base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!cfg_text.contains("SUPER_SECRET_ADDON_KEY"));
    assert!(!cfg_text.contains("REAL_NZBCHECK_KEY"));
    assert!(cfg_text.contains("••••••••"));

    let idx_text = client
        .get(format!("{}/api/indexers", addon_base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!idx_text.contains("SECRET_INDEXER_KEY_999"));

    let nntp_text = client
        .get(format!("{}/api/nntp", addon_base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!nntp_text.contains("SECRET_NNTP_USER"));
    assert!(!nntp_text.contains("SECRET_NNTP_PASS"));

    // PUT /api/config with masked secret preserves existing secret
    let put_resp = client
        .put(format!("{}/api/config", addon_base))
        .json(&json!({
            "ADDON_SHARED_SECRET": "••••••••",
            "OFFICIAL_SERVER_COMPAT": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    assert_eq!(state.cfg.addon_shared_secret(), "SUPER_SECRET_ADDON_KEY");
    assert!(!state.cfg.official_server_compat());

    // Reverse proxy terminating HTTPS: use the forwarded scheme and Host.
    let proxy_host = "usenet.example.lan";
    let proxy_manifest: Value = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/manifest.json",
            addon_base
        ))
        .header("Host", proxy_host)
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        proxy_manifest["logo"],
        format!("https://{}/assets/icon.png", proxy_host)
    );

    let proxy_page = client
        .get(format!("{}/configure", addon_base))
        .header("Host", proxy_host)
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(proxy_page.contains(&format!(
        "id=\"install-stremio\" href=\"stremio://{}/SUPER_SECRET_ADDON_KEY/manifest.json\"",
        proxy_host
    )));
    assert!(proxy_page.contains(&format!(
        "data-url=\"https://{}/SUPER_SECRET_ADDON_KEY/manifest.json\"",
        proxy_host
    )));

    let proxy_streams: Value = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/stream/movie/tt15239678.json",
            addon_base
        ))
        .header("Host", proxy_host)
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let proxy_streams = proxy_streams["streams"].as_array().unwrap();
    assert!(!proxy_streams.is_empty());
    for s in proxy_streams {
        let raw = s["url"].as_str().unwrap();
        if s["description"]
            .as_str()
            .unwrap()
            .starts_with("HDR10 (DV removed)")
        {
            let u = url::Url::parse(raw).unwrap();
            let media = u
                .query_pairs()
                .find(|(k, _)| k == "mediaURL")
                .unwrap()
                .1
                .into_owned();
            assert!(media.starts_with(&format!("https://{}/play/", proxy_host)));
        } else {
            assert!(raw.starts_with(&format!("https://{}/play/", proxy_host)));
        }
    }

    let ignored: Value = client
        .get(format!(
            "{}/SUPER_SECRET_ADDON_KEY/manifest.json",
            addon_base
        ))
        .header("Host", proxy_host)
        .header("X-Forwarded-Proto", "javascript")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        ignored["logo"],
        format!("http://{}/assets/icon.png", proxy_host)
    );
}
