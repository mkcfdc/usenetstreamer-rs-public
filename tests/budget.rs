//! Background NZB budget, reported indexer limits, caching and prewarming.

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use usenetstreamer_rs::{
    availability::{check_one, CheckTarget},
    cache::{keys, md5_hex},
    db::Db,
    indexer::{search_indexers_with_outcome, SearchOptions, SearchResult},
    AppState,
};

const NZB: &str = "<nzb><file subject='a.mkv'><segments><segment bytes='10' number='1'>m1@t</segment></segments></file></nzb>";

#[derive(Default)]
struct Mock {
    downloads: AtomicUsize,
    search_mode: AtomicUsize,
    checks: Mutex<Vec<Value>>,
    prewarms: Mutex<Vec<Value>>,
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            l,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{}", addr)
}

async fn download(State(m): State<Arc<Mock>>, Path(name): Path<String>) -> Response {
    m.downloads.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    if name.starts_with("limited") {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "600")],
            "rate limited",
        )
            .into_response();
    }
    if name.starts_with("headerlimit") {
        return (
            [("x-ratelimit-limit", "10"), ("x-ratelimit-remaining", "2")],
            NZB,
        )
            .into_response();
    }
    NZB.into_response()
}

async fn search(State(m): State<Arc<Mock>>) -> Response {
    match m.search_mode.load(Ordering::SeqCst) {
        0 => Json(json!({
            "channel":{"item":[]},
            "apilimits":{"@attributes":{"apicurrent":"2","apimax":"100","grabcurrent":"80","grabmax":"100"}}
        }))
        .into_response(),
        _ => (
            [(header::CONTENT_TYPE, "text/xml")],
            r#"<rss><channel><apilimits apiCurrent="80" apiMax="100" grabCurrent="1" grabMax="100"></apilimits></channel></rss>"#,
        )
            .into_response(),
    }
}

struct Env {
    path: PathBuf,
    state: Arc<AppState>,
    mock: Arc<Mock>,
    base: String,
    addon: String,
}

async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let m1 = mock.clone();
    let m2 = mock.clone();
    let base = serve(
        Router::new()
            .route("/nzb/:name", get(download).with_state(mock.clone()))
            .route("/api", get(search).with_state(mock.clone()))
            .route(
                "/nzb/check",
                post(move |Json(v): Json<Value>| {
                    let m = m1.clone();
                    async move {
                        m.checks.lock().unwrap().push(v);
                        Json(json!({"available":true,"checked":20,"present":20,"errors":0}))
                    }
                }),
            )
            .route(
                "/nzb/prewarm",
                post(move |Json(v): Json<Value>| {
                    let m = m2.clone();
                    async move {
                        m.prewarms.lock().unwrap().push(v);
                        Json(json!({"status":"warmed"}))
                    }
                }),
            ),
    )
    .await;
    let path = std::env::temp_dir().join(format!(
        "usenet_budget_{}_{}.db",
        std::process::id(),
        rand::random::<u64>()
    ));
    let state = open(&path);
    state.db.add_indexer("NZBGeek", &base, "SECRETKEY").unwrap();
    state
        .db
        .update_setting("STREMIO_SERVER_URL", &base)
        .unwrap();
    let addon = serve(usenetstreamer_rs::http::build_router(state.clone())).await;
    Env {
        path,
        state,
        mock,
        base,
        addon,
    }
}

fn open(path: &std::path::Path) -> Arc<AppState> {
    let db = Arc::new(Db::open(path).unwrap());
    db.update_setting("REDIS_URL", "").unwrap();
    db.update_setting("INDEXING_METHOD", "direct").unwrap();
    db.update_setting("ADDON_SHARED_SECRET", "testsecret")
        .unwrap();
    Arc::new(AppState::new(db))
}

impl Env {
    fn target(&self, name: &str) -> CheckTarget {
        let download_url = format!("{}/nzb/{}", self.base, name);
        CheckTarget {
            hash: md5_hex(&download_url),
            download_url,
            indexer: Some("NZBGeek".into()),
        }
    }
    async fn check(&self, name: &str) -> Option<&'static str> {
        check_one(&self.state, "", &self.target(name)).await
    }
    fn budget(&self) -> Value {
        self.state.db.indexer_budget_status()["indexers"][0].clone()
    }
    async fn user_download(&self, name: &str) -> StatusCode {
        let t = self.target(name);
        let token = t.hash.clone();
        self.state
            .cache
            .set_string("", &keys::nzb_token(&token), &t.download_url, 600)
            .await;
        reqwest::get(format!("{}/nzb/{}.nzb", self.addon, token))
            .await
            .unwrap()
            .status()
    }
}

#[tokio::test]
async fn budget_limits_background_downloads_but_not_cached_or_user_downloads() {
    let e = env().await;
    assert_eq!(e.budget()["dailyLimit"], 50);
    e.state
        .db
        .update_setting("BACKGROUND_NZB_DAILY_LIMITS", "NZBGeek=2")
        .unwrap();

    // Concurrent checks for one release download it once.
    let t = e.target("one");
    let (a, b, c) = tokio::join!(
        check_one(&e.state, "", &t),
        check_one(&e.state, "", &t),
        e.user_download("one"),
    );
    assert_eq!(a, Some("ok"));
    assert_eq!(b, Some("ok"));
    assert_eq!(c, StatusCode::OK);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 1);
    assert!(e.mock.checks.lock().unwrap()[0].get("sample").is_none());

    // Reset usage for a separate app by using another fixture would also work;
    // here the concurrent user request may have downloaded first, so consume
    // whatever background budget remains.
    for i in 0..4 {
        let _ = e.check(&format!("next{}", i)).await;
    }
    let before = e.mock.downloads.load(Ordering::SeqCst);
    assert_eq!(e.check("exhausted").await, None);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), before);
    assert_eq!(e.budget()["backgroundFetches"], 2);
    assert_eq!(e.budget()["remaining"], 0);

    // Cache of a previously downloaded NZB still works after exhaustion.
    e.state.cache.del("", &keys::availability(&t.hash)).await;
    assert_eq!(check_one(&e.state, "", &t).await, Some("ok"));
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), before);

    // User-initiated download is independent of the background budget.
    assert_eq!(e.user_download("user").await, StatusCode::OK);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), before + 1);
    assert_eq!(e.budget()["backgroundFetches"], 2);

    // Budget survives a restart.
    let reopened = open(&e.path);
    assert_eq!(
        reopened.db.indexer_budget_status()["indexers"][0]["backgroundFetches"],
        2
    );

    let health: Value = reqwest::get(format!("{}/api/health", e.addon))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health["backgroundNzbBudget"]["indexers"][0]["backgroundFetches"],
        2
    );
    assert!(!health.to_string().contains("SECRETKEY"));
}

#[tokio::test]
async fn backoff_and_reported_limits_stop_background_downloads() {
    let e = env().await;
    assert_eq!(e.check("limited1").await, None);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(e.check("afterlimit").await, None);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(e.budget()["blocked"], "backoff");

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

    for mode in [0, 1] {
        let e = env().await;
        e.mock.search_mode.store(mode, Ordering::SeqCst);
        let mut o = SearchOptions {
            imdb_id: opts.imdb_id.clone(),
            tvdb_id: None,
            tmdb_id: None,
            name: opts.name.clone(),
            year: opts.year.clone(),
            media_type: opts.media_type.clone(),
            limit: 10,
            season: None,
            episode: None,
        };
        o.limit = 10;
        let _ = search_indexers_with_outcome(&e.state.http, &e.state.cfg, &e.state.db, &o).await;
        let b = e.budget();
        assert_eq!(
            b["blocked"],
            if mode == 0 {
                "indexer-grab-limit"
            } else {
                "indexer-api-limit"
            },
            "{}",
            b
        );
        assert_eq!(e.check("blocked").await, None);
        assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 0);
        assert_eq!(e.user_download("user").await, StatusCode::OK);
    }

    let e = env().await;
    assert_eq!(e.check("headerlimit").await, Some("ok"));
    assert_eq!(e.budget()["blocked"], "indexer-rate-limit");
    assert_eq!(e.check("another").await, None);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn prewarms_only_the_best_verified_release_once_without_extra_downloads() {
    let e = env().await;
    e.state
        .cache
        .set_json(
            "",
            &keys::cinemeta("movie", "tt1000001"),
            &json!({"name":"Dune","year":"2021","imdbId":"tt1000001"}),
            3600,
        )
        .await;
    let results: Vec<SearchResult> = (0..2)
        .map(|i| {
            serde_json::from_value(json!({
                "guid":format!("g{}",i),
                "title":format!("Dune.2021.2160p.WEB-DL.H265-GRP{}",i),
                "downloadUrl":e.target(&format!("r{}",i)).download_url,
                "size":1000,
                "fileName":format!("Dune.2021.2160p.WEB-DL.H265-GRP{}",i),
                "indexer":"NZBGeek","age":i+1,"protocol":"usenet"
            }))
            .unwrap()
        })
        .collect();
    e.state
        .cache
        .set_json("", &keys::search("tt1000001", None, None), &results, 3600)
        .await;
    e.state
        .db
        .update_setting("ADDON_BASE_URL", &e.addon)
        .unwrap();
    let url = format!("{}/testsecret/stream/movie/tt1000001.json", e.addon);
    for _ in 0..2 {
        let r = reqwest::get(&url).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        for _ in 0..50 {
            if !e.mock.prewarms.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let p = e.mock.prewarms.lock().unwrap().clone();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0]["nzb"], NZB);
    assert_eq!(e.mock.downloads.load(Ordering::SeqCst), 2);
}
