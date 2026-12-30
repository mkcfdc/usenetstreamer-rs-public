use axum::response::IntoResponse;
use axum::{extract::Path, http::StatusCode, routing::get, Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use usenetstreamer_rs::cache::{keys, SEARCH_TTL_SEC};
use usenetstreamer_rs::db::{Db, NewNntpServer};
use usenetstreamer_rs::http::build_router;
use usenetstreamer_rs::indexer::SearchResult;
use usenetstreamer_rs::AppState;

#[derive(Default)]
struct Mock {
    mode: Mutex<HashMapMode>,
    calls: Mutex<HashMapMode>,
    healthy_enabled: AtomicUsize,
}
type HashMapMode = std::collections::HashMap<String, usize>;

impl Mock {
    fn set(&self, name: &str, mode: usize) {
        self.mode.lock().unwrap().insert(name.into(), mode);
    }
    fn count(&self, name: &str) -> usize {
        *self.calls.lock().unwrap().get(name).unwrap_or(&0)
    }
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

struct Env {
    mock: Arc<Mock>,
    db: Arc<Db>,
    state: Arc<AppState>,
    base: String,
    path: std::path::PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn env(name: &str, initial: usize) -> Env {
    static N: AtomicUsize = AtomicUsize::new(0);
    let mock = Arc::new(Mock::default());
    mock.set("limited", initial);
    let m = mock.clone();
    let upstream = serve(
        Router::new()
            .route(
                "/cinemeta/meta/:media_type/:id",
                get(|| async {
                    Json(json!({"meta":{"name":"Dune Part Two","releaseInfo":"2024","imdb_id":"tt15239678"}}))
                }),
            )
            .route(
                "/:idx/api",
                get(move |Path(idx): Path<String>| {
                    let m = m.clone();
                    async move {
                        *m.calls.lock().unwrap().entry(idx.clone()).or_default() += 1;
                        let mode = if idx == "healthy" {
                            if m.healthy_enabled.load(Ordering::SeqCst) == 1 { 4 } else { 3 }
                        } else {
                            *m.mode.lock().unwrap().get(&idx).unwrap_or(&0)
                        };
                        match mode {
                            0 => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")], "slow down").into_response(),
                            1 => (StatusCode::OK, r#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#).into_response(),
                            2 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                            3 => Json(json!({"channel":{}})).into_response(),
                            4 => Json(json!({"channel":{"item":[{
                                "title": if idx == "healthy" {"Dune.Part.Two.2024.1080p.WEB-DL.H264-HEALTHY"} else {"Dune.Part.Two.2024.2160p.WEB-DL.H265-LIMITED"},
                                "guid": format!("https://mock.idx/details/{idx}"),
                                "link": format!("https://mock.idx/download/{idx}.nzb"),
                                "size": 1000000
                            }]}})).into_response(),
                            5 => (StatusCode::OK, "not json").into_response(),
                            6 => Json(json!({"error":{"code":500,"description":"Request limit reached"}})).into_response(),
                            7 => (StatusCode::OK, r#"<error code="201" description="Incorrect parameter"/>"#).into_response(),
                            10 => {
                                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                                StatusCode::OK.into_response()
                            }
                            9 => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], "slow down").into_response(),
                            _ => (StatusCode::OK, "<rss><channel></channel></rss>").into_response(),
                        }
                    }
                }),
            ),
    )
    .await;
    let path = std::env::temp_dir().join(format!(
        "usenet_ratelimit_{}_{}_{}.db",
        std::process::id(),
        name,
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_file(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    let state = Arc::new(AppState::new(db.clone()));
    let base = serve(build_router(state.clone())).await;
    for (k, v) in [
        ("ADDON_BASE_URL", base.clone()),
        ("ADDON_SHARED_SECRET", "testsecret".into()),
        ("REDIS_URL", "".into()),
        ("INDEXING_METHOD", "direct".into()),
        ("CINEMETA_URL", format!("{upstream}/cinemeta")),
        ("NZB_CHECK_URL", "".into()),
    ] {
        db.update_setting(k, &v).unwrap();
    }
    db.add_indexer("limited", &format!("{upstream}/limited"), "key1")
        .unwrap();
    db.add_indexer("healthy", &format!("{upstream}/healthy"), "key2")
        .unwrap();
    db.add_nntp_server(&NewNntpServer {
        name: "TestNews".into(),
        host: "news.example.com".into(),
        port: 563,
        username: None,
        password: None,
        ssl: 1,
        connection_count: 1,
        priority: 0,
    })
    .unwrap();
    Env {
        mock,
        db,
        state,
        base,
        path,
    }
}

impl Env {
    async fn search(&self, id: &str) -> usize {
        self.state
            .cache
            .set_json(
                "",
                &keys::cinemeta("movie", id),
                &json!({"name":"Dune Part Two","year":"2024","imdbId":id}),
                3600,
            )
            .await;
        let v: Value = reqwest::Client::new()
            .get(format!("{}/testsecret/stream/movie/{}.json", self.base, id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["streams"].as_array().expect("streams array").len()
    }
    async fn cached(&self, id: &str) -> Option<Vec<SearchResult>> {
        self.state
            .cache
            .get_json("", &keys::search(id, None, None))
            .await
    }
}

#[tokio::test]
async fn rate_limits_and_errors_are_not_cached() {
    for (i, mode) in [0usize, 1, 2, 5, 6, 7].into_iter().enumerate() {
        let e = env(&format!("case{i}"), mode).await;
        let id = "tt1000001";
        // Entries from the unused v2 namespace are ignored.
        e.state
            .cache
            .set_json(
                "",
                &format!("search:v2:{id}"),
                &Vec::<SearchResult>::new(),
                SEARCH_TTL_SEC,
            )
            .await;

        assert_eq!(e.search(id).await, 0);
        assert!(e.cached(id).await.is_none(), "mode {mode} was cached");
        assert_eq!(e.mock.count("limited"), 1);

        e.mock.set("limited", 4);
        let limited = matches!(mode, 0 | 1 | 6);
        if limited {
            assert_eq!(e.search(id).await, 0);
            assert_eq!(e.search("tt1000002").await, 0);
            assert_eq!(
                e.mock.count("limited"),
                1,
                "mode {mode} did not back off across searches"
            );
            assert!(e.cached(id).await.is_none());
            // The healthy indexer supplied a successful empty response, reused on retry.
            assert_eq!(e.mock.count("healthy"), 2);
        } else {
            assert_eq!(e.search(id).await, 1, "mode {mode}");
            assert_eq!(e.mock.count("limited"), 2);
            assert_eq!(e.mock.count("healthy"), 1);
            assert_eq!(e.cached(id).await.unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn partial_results_reuse_successes_and_recover() {
    let e = env("partial", 2).await;
    e.mock.healthy_enabled.store(1, Ordering::SeqCst);
    let id = "tt1000003";
    assert_eq!(e.search(id).await, 1);
    assert!(e.cached(id).await.is_none());

    e.mock.set("limited", 4);
    assert_eq!(e.search(id).await, 2);
    assert_eq!(e.mock.count("healthy"), 1);
    assert_eq!(e.mock.count("limited"), 2);
    assert_eq!(e.cached(id).await.unwrap().len(), 2);

    assert_eq!(e.search(id).await, 2);
    assert_eq!(e.mock.count("healthy"), 1);
    assert_eq!(e.mock.count("limited"), 2);
}

#[tokio::test]
async fn genuine_empty_results_are_cached() {
    for (i, mode) in [3usize, 8].into_iter().enumerate() {
        let e = env(&format!("empty{i}"), mode).await;
        let id = "tt1000004";
        assert_eq!(e.search(id).await, 0);
        assert!(e.cached(id).await.unwrap().is_empty());
        assert_eq!(e.search(id).await, 0);
        assert_eq!(e.mock.count("limited"), 1);
        assert_eq!(e.mock.count("healthy"), 1);
        assert_eq!(e.db.get_enabled_indexers().len(), 2);
    }
}

#[tokio::test]
async fn retry_after_expiry_allows_recovery() {
    let e = env("expiry", 9).await;
    e.mock.healthy_enabled.store(1, Ordering::SeqCst);
    assert_eq!(e.search("tt1000005").await, 1);
    e.mock.set("limited", 4);
    assert_eq!(e.search("tt1000006").await, 1);
    assert_eq!(e.mock.count("limited"), 1);

    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(e.search("tt1000005").await, 2);
    assert_eq!(e.mock.count("limited"), 2);
    assert_eq!(e.mock.count("healthy"), 2);
}

#[tokio::test]
async fn slow_indexer_returns_partial_results_before_deadline() {
    let e = env("slow", 10).await;
    e.mock.healthy_enabled.store(1, Ordering::SeqCst);
    let start = std::time::Instant::now();
    assert_eq!(e.search("tt1000010").await, 1);
    let elapsed = start.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(8), "{elapsed:?}");
    assert!(e.cached("tt1000010").await.is_none());
}

#[tokio::test]
async fn hard_deadline_applies_when_no_results_arrive() {
    let e = env("hard", 10).await;
    let start = std::time::Instant::now();
    assert_eq!(e.search("tt1000011").await, 0);
    let elapsed = start.elapsed();
    assert!(elapsed >= std::time::Duration::from_secs(5), "{elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(8), "{elapsed:?}");
}

#[tokio::test]
async fn backoff_returns_without_waiting_and_shared_cache_skips_indexers() {
    let e = env("shared", 0).await;
    e.mock.healthy_enabled.store(1, Ordering::SeqCst);
    assert_eq!(e.search("tt1000012").await, 1);
    let start = std::time::Instant::now();
    assert_eq!(e.search("tt1000013").await, 1);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    assert_eq!(e.mock.count("limited"), 1);

    assert_eq!(keys::search("tt1000014", None, None), "search:tt1000014");
    assert_eq!(
        keys::search("tt1000014", Some(1), Some(2)),
        "search:tt1000014:1:2"
    );
    let shared: Vec<SearchResult> = serde_json::from_value(json!([{
        "guid":"shared-guid","title":"Dune.Part.Two.2024.1080p.WEB-DL-SHARED",
        "downloadUrl":"https://mock.idx/shared.nzb","size":1000,
        "fileName":"Dune.Part.Two.2024.1080p.WEB-DL-SHARED","indexer":"nzbgeek",
        "age":1,"protocol":"usenet"
    }]))
    .unwrap();
    e.state
        .cache
        .set_json("", "search:tt1000014", &shared, SEARCH_TTL_SEC)
        .await;
    let before = (e.mock.count("limited"), e.mock.count("healthy"));
    assert_eq!(e.search("tt1000014").await, 1);
    assert_eq!(before, (e.mock.count("limited"), e.mock.count("healthy")));
}

#[tokio::test]
async fn unavailable_redis_does_not_delay_search_by_seconds() {
    let e = env("redis", 4).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    e.db.update_setting("REDIS_URL", &format!("redis://{addr}"))
        .unwrap();
    let start = std::time::Instant::now();
    assert_eq!(e.search("tt1000015").await, 1);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
}
