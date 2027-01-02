use axum::{
    extract::Query,
    http::{header, StatusCode},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use usenetstreamer_rs::db::Db;
use usenetstreamer_rs::http::build_router;
use usenetstreamer_rs::AppState;

async fn spawn_disc_mock_upstream() -> String {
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
                        "name": "Test Movie",
                        "releaseInfo": "2024",
                        "imdb_id": "tt9999001"
                    }
                }))
            }),
        )
        .route(
            "/indexer/api",
            get(move |Query(_q): Query<HashMap<String, String>>| {
                let base_url = base_for_idx.clone();
                async move {
                    let body = json!({
                        "channel": {
                            "item": [
                                {
                                    "guid": "disc-dvd-1",
                                    "title": "Test.Movie.2024.DVD9.NTSC.VIDEO_TS-GRP",
                                    "link": format!("{}/nzb/disc-dvd-1.nzb", base_url),
                                    "size": 7_500_000_000u64,
                                    "pubDate": "Mon, 01 Jan 2027 10:00:00 +0000"
                                },
                                {
                                    "guid": "disc-bd-1",
                                    "title": "Test.Movie.2024.1080p.COMPLETE.BLURAY-GRP",
                                    "link": format!("{}/nzb/disc-bd-1.nzb", base_url),
                                    "size": 38_000_000_000u64,
                                    "pubDate": "Mon, 01 Jan 2027 10:00:00 +0000"
                                },
                                {
                                    "guid": "normal-1080p-1",
                                    "title": "Test.Movie.2024.1080p.BluRay.x264.AC3-GRP",
                                    "link": format!("{}/nzb/normal-1080p-1.nzb", base_url),
                                    "size": 10_000_000_000u64,
                                    "pubDate": "Mon, 01 Jan 2027 10:00:00 +0000"
                                }
                            ]
                        }
                    });
                    (StatusCode::OK, Json(body))
                }
            }),
        );

    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    base
}

#[tokio::test]
async fn disc_releases_are_labeled_demoted_and_can_be_hidden() {
    let upstream = spawn_disc_mock_upstream().await;
    let dir = std::env::temp_dir().join(format!("usenet-disc-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let db_path = dir.join("test.db");
    let _ = std::fs::remove_file(&db_path);

    std::env::set_var("CINEMETA_URL", format!("{}/cinemeta/meta", upstream));
    let db = Arc::new(Db::open(&db_path).unwrap());
    db.update_setting("ADDON_SHARED_SECRET", "testsecret")
        .unwrap();
    db.update_setting("ADDON_BASE_URL", "http://127.0.0.1:7000")
        .unwrap();
    db.update_setting("REDIS_URL", "redis://127.0.0.1:1")
        .unwrap();
    db.update_setting("INDEXING_METHOD", "direct").unwrap();
    db.update_setting("BACKGROUND_NZB_DAILY_LIMIT", "0")
        .unwrap();
    db.add_indexer("TestIdx", &format!("{}/indexer", upstream), "dummy")
        .unwrap();

    let state = Arc::new(AppState::new(db.clone()));
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = reqwest::Client::new();
    let url = format!("http://{}/testsecret/stream/movie/tt9999001.json", addr);
    let resp: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let streams = resp["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 3, "expected all 3 releases by default");

    // 1080p group comes first: normal release first, BD disc image second.
    assert!(
        !streams[0]["name"].as_str().unwrap().contains("Disc image"),
        "normal release should rank first: {:?}",
        streams[0]["name"]
    );
    assert!(
        streams[1]["name"].as_str().unwrap().contains("Disc image"),
        "BD disc should be labeled Disc image: {:?}",
        streams[1]["name"]
    );
    assert!(streams[1]["description"]
        .as_str()
        .unwrap()
        .contains("Disc image"));
    // DVD disc image ranks last.
    assert!(
        streams[2]["name"].as_str().unwrap().contains("Disc image"),
        "DVD disc should be labeled Disc image: {:?}",
        streams[2]["name"]
    );

    // Enable HIDE_DISC_RELEASES via /api/config and confirm only normal release remains.
    let put = client
        .put(format!("http://{}/api/config", addr))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&json!({ "HIDE_DISC_RELEASES": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::OK);

    let resp2: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let streams2 = resp2["streams"].as_array().unwrap();
    assert_eq!(streams2.len(), 1, "disc releases should be hidden");
    assert!(!streams2[0]["name"].as_str().unwrap().contains("Disc image"));

    let _ = std::fs::remove_dir_all(&dir);
}
