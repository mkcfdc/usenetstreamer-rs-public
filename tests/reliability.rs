//! Tests for DrunkenSlug XML fallback, partial search caching, NZB download cache + 429 backoff,
//! availability checks, mid-stream failure recording, and cross-resolution demotion.

use axum::{
    extract::Query,
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::net::TcpListener;
use usenetstreamer_rs::availability::{check_one, CheckTarget, AVAIL_MISSING, AVAIL_OK};
use usenetstreamer_rs::cache::{keys, md5_hex};
use usenetstreamer_rs::db::Db;
use usenetstreamer_rs::indexer::{search_indexers_with_outcome, SearchOptions};
use usenetstreamer_rs::AppState;

async fn spawn(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

fn temp_state(tag: &str) -> Arc<AppState> {
    let path = std::env::temp_dir().join(format!(
        "usenetstreamer_rel_{}_{}_{}.db",
        tag,
        std::process::id(),
        rand::random::<u32>()
    ));
    let db = Arc::new(Db::open(&path).unwrap());
    let state = Arc::new(AppState::new(db));
    let _ = state.db.update_setting("REDIS_URL", "");
    let _ = state.db.update_setting("INDEXING_METHOD", "direct");
    let _ = state.db.update_setting("ADDON_SHARED_SECRET", "testsecret");
    state
}

#[tokio::test]
async fn drunkenslug_no_channel_json_falls_back_to_xml() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = hits.clone();
    let mock = Router::new().route(
        "/api",
        get(move |Query(q): Query<HashMap<String, String>>| {
            let hits = hits_c.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if q.get("o").map(String::as_str) == Some("json") {
                    // Simulate weird JSON response with no channel key
                    Json(json!({ "status": "use xml" })).into_response()
                } else {
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
                    <rss version="2.0"><channel>
                        <item>
                            <title>Test.Movie.2024.1080p.WEB-DL-GRP</title>
                            <link>https://example.invalid/getnzb/abc.nzb</link>
                            <guid>abc123</guid>
                            <enclosure url="https://example.invalid/getnzb/abc.nzb" length="5000000000" type="application/x-nzb"/>
                        </item>
                    </channel></rss>"#;
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/xml")],
                        xml,
                    )
                        .into_response()
                }
            }
        }),
    );
    let base = spawn(mock).await;
    let state = temp_state("xmlfallback");
    state
        .db
        .add_indexer("DrunkenSlugMock", &base, "key1")
        .unwrap();

    let opts = SearchOptions {
        imdb_id: Some("tt1234567".into()),
        tvdb_id: None,
        tmdb_id: None,
        name: Some("Test Movie".into()),
        year: Some("2024".into()),
        media_type: "movie".into(),
        limit: 10,
        season: None,
        episode: None,
    };
    let (results, outcome) =
        search_indexers_with_outcome(&state.http, &state.cfg, &state.db, &opts).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].title, "Test.Movie.2024.1080p.WEB-DL-GRP");
    assert!(outcome.all_succeeded);
    assert!(outcome.any_succeeded);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn partial_indexer_failure_still_succeeds_and_persistent_errors_backoff() {
    let bad_hits = Arc::new(AtomicUsize::new(0));
    let bad_hits_c = bad_hits.clone();
    let good_mock = Router::new().route(
        "/api",
        get(|| async {
            Json(json!({
                "channel": {
                    "item": [{
                        "title": "Good.Movie.2024.1080p.WEB-DL-GRP",
                        "link": "https://example.invalid/good.nzb",
                        "guid": "good1",
                        "size": 4000000000u64
                    }]
                }
            }))
        }),
    );
    let bad_mock = Router::new().route(
        "/api",
        get(move || {
            let hits = bad_hits_c.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::INTERNAL_SERVER_ERROR, "broken").into_response()
            }
        }),
    );
    let good_base = spawn(good_mock).await;
    let bad_base = spawn(bad_mock).await;

    let state = temp_state("partial");
    state.db.add_indexer("GoodIdx", &good_base, "k1").unwrap();
    state.db.add_indexer("BrokenIdx", &bad_base, "k2").unwrap();

    for i in 0..4 {
        let opts = SearchOptions {
            imdb_id: Some(format!("tt900000{}", i)),
            tvdb_id: None,
            tmdb_id: None,
            name: Some("Good Movie".into()),
            year: Some("2024".into()),
            media_type: "movie".into(),
            limit: 10,
            season: None,
            episode: None,
        };
        let (results, outcome) =
            search_indexers_with_outcome(&state.http, &state.cfg, &state.db, &opts).await;
        assert_eq!(results.len(), 1);
        assert!(outcome.any_succeeded);
        assert!(!outcome.all_succeeded);
    }
    // After 3 consecutive errors, BrokenIdx enters backoff and is NOT hit on the 4th search.
    assert_eq!(bad_hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn nzb_download_is_cached_and_429_triggers_backoff() {
    let ok_hits = Arc::new(AtomicUsize::new(0));
    let ok_hits_c = ok_hits.clone();
    let rl_hits = Arc::new(AtomicUsize::new(0));
    let rl_hits_c = rl_hits.clone();

    let ok_idx = Router::new().route(
        "/getnzb/1.nzb",
        get(move || {
            let hits = ok_hits_c.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/x-nzb")],
                    "<nzb><file subject='a.mkv'><segments><segment bytes='10' number='1'>m1@t</segment></segments></file></nzb>",
                )
            }
        }),
    );
    let rl_idx = Router::new().route(
        "/getnzb/rl.nzb",
        get(move || {
            let hits = rl_hits_c.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(header::RETRY_AFTER, "600")],
                    "rate limited",
                )
            }
        }),
    );
    let ok_base = spawn(ok_idx).await;
    let rl_base = spawn(rl_idx).await;

    let state = temp_state("nzbcache");
    state.db.add_indexer("OkIdx", &ok_base, "k1").unwrap();
    state.db.add_indexer("RlIdx", &rl_base, "k2").unwrap();
    let addon_base = spawn(usenetstreamer_rs::http::build_router(state.clone())).await;

    let ok_url = format!("{}/getnzb/1.nzb", ok_base);
    let rl_url = format!("{}/getnzb/rl.nzb", rl_base);
    let tok_ok = "aaaa1111aaaa1111";
    let tok_rl = "bbbb2222bbbb2222";
    state
        .cache
        .set_string("", &keys::nzb_token(tok_ok), &ok_url, 600)
        .await;
    state
        .cache
        .set_string("", &keys::nzb_token(tok_rl), &rl_url, 600)
        .await;

    let client = reqwest::Client::new();
    // Fetch twice -> upstream hit only once thanks to NZB body cache
    let r1 = client
        .get(format!("{}/nzb/{}.nzb", addon_base, tok_ok))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = client
        .get(format!("{}/nzb/{}.nzb", addon_base, tok_ok))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(ok_hits.load(Ordering::SeqCst), 1);

    // Fetch 429 twice -> second call is blocked locally by backoff, upstream hit only once
    let e1 = client
        .get(format!("{}/nzb/{}.nzb", addon_base, tok_rl))
        .send()
        .await
        .unwrap();
    assert_eq!(e1.status(), StatusCode::TOO_MANY_REQUESTS);
    let e2 = client
        .get(format!("{}/nzb/{}.nzb", addon_base, tok_rl))
        .send()
        .await
        .unwrap();
    assert_eq!(e2.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(rl_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn availability_check_and_midstream_failure_demote_across_resolutions() {
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let stream_hits_c = stream_hits.clone();

    let mock_server = Router::new()
        .route(
            "/nzb/check",
            post(|Json(body): Json<Value>| async move {
                let nzb = body["nzb"].as_str().unwrap_or("");
                if nzb.contains("dead@msg") {
                    Json(json!({
                        "available": false,
                        "reason": "missing-article",
                        "checked": 1,
                        "present": 0,
                        "missing": 1
                    }))
                } else {
                    Json(json!({
                        "available": true,
                        "reason": null,
                        "checked": 1,
                        "present": 1,
                        "missing": 0
                    }))
                }
            }),
        )
        .route(
            "/nzb/create/:key",
            post(|axum::extract::Path(key): axum::extract::Path<String>| async move {
                Json(json!({
                    "key": key,
                    "files": [{ "index": 0, "name": "movie.mkv", "length": 1000, "segments": 1 }]
                }))
            }),
        )
        .route(
            "/nzb/stream",
            get(move || {
                let hits = stream_hits_c.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    // Stream one chunk, pause so HTTP 200 headers flush, then abort (simulating mid-stream NNTP 430)
                    let stream = futures_util::stream::unfold(0u8, |step| async move {
                        match step {
                            0 => Some((Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from_static(b"0123456789")), 1)),
                            1 => {
                                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                                Some((Err(std::io::Error::other("430 missing article")), 2))
                            }
                            _ => None,
                        }
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .body(axum::body::Body::from_stream(stream))
                        .unwrap()
                }
            }),
        );
    let srv_base = spawn(mock_server).await;

    let nzb_idx = Router::new()
        .route(
            "/dead.nzb",
            get(|| async { "<nzb><file subject='m.mkv'><segments><segment bytes='10' number='1'>dead@msg</segment></segments></file></nzb>" }),
        )
        .route(
            "/ok.nzb",
            get(|| async { "<nzb><file subject='m.mkv'><segments><segment bytes='10' number='1'>ok@msg</segment></segments></file></nzb>" }),
        );
    let idx_base = spawn(nzb_idx).await;

    let state = temp_state("avail_midstream");
    let _ = state.db.update_setting("STREMIO_SERVER_URL", &srv_base);
    let _ = state.db.update_setting("PLAYBACK_MODE", "proxy");
    let addon_base = spawn(usenetstreamer_rs::http::build_router(state.clone())).await;

    let dead_url = format!("{}/dead.nzb", idx_base);
    let ok_url = format!("{}/ok.nzb", idx_base);
    let dead_hash = md5_hex(&dead_url);
    let ok_hash = md5_hex(&ok_url);

    let v_dead = check_one(
        &state,
        "",
        &CheckTarget {
            hash: dead_hash.clone(),
            download_url: dead_url.clone(),
            indexer: None,
        },
    )
    .await;
    assert_eq!(v_dead, Some(AVAIL_MISSING));

    let v_ok = check_one(
        &state,
        "",
        &CheckTarget {
            hash: ok_hash.clone(),
            download_url: ok_url.clone(),
            indexer: None,
        },
    )
    .await;
    assert_eq!(v_ok, Some(AVAIL_OK));

    // Mid-stream premature EOF on /play/:token marks release failed and stops retry storms
    let tok = "cccc3333cccc3333";
    state
        .cache
        .set_string("", &keys::nzb_token(tok), &ok_url, 600)
        .await;
    let client = reqwest::Client::new();
    let p1 = client
        .get(format!("{}/play/{}", addon_base, tok))
        .send()
        .await
        .unwrap();
    let _ = p1.bytes().await; // consumes stream and triggers premature-EOF detection
    assert_eq!(stream_hits.load(Ordering::SeqCst), 1);

    // Second request must return fallback video locally without hitting mock_server again
    let p2 = client
        .get(format!("{}/play/{}", addon_base, tok))
        .send()
        .await
        .unwrap();
    assert_eq!(p2.status(), StatusCode::OK);
    assert!(p2.headers().get("x-nzbdav-failure").is_some());
    assert_eq!(stream_hits.load(Ordering::SeqCst), 1);
}
