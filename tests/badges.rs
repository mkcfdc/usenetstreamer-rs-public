//! Stream badges, removal of dead releases, failure rechecks, and client cancellations.

use axum::{
    body::Body,
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::stream;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use usenetstreamer_rs::{
    cache::{keys, md5_hex},
    db::Db,
    http::build_router,
    indexer::SearchResult,
    AppState,
};

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    format!("http://{}", addr)
}

struct Fixture {
    state: Arc<AppState>,
    base: String,
    urls: Vec<String>,
    // 0 = open stream, 1 = truncated upstream, 2 = upstream error
    media: Arc<AtomicUsize>,
    // 0 = unavailable checker, 1 = allow checks
    checks: Arc<AtomicUsize>,
}

const NAMES: [&str; 5] = ["good", "dead", "other", "fourth", "fifth"];

async fn fixture() -> Fixture {
    let media = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let m = media.clone();
    let c = checks.clone();
    let upstream = serve(
        Router::new()
            .route(
                "/:name",
                get(|Path(name): Path<String>| async move {
                    format!(
                        "<nzb><file subject='m.mkv'><segments><segment bytes='10' number='1'>{name}@msg</segment></segments></file></nzb>"
                    )
                }),
            )
            .route(
                "/nzb/check",
                post(move |Json(body): Json<Value>| async move {
                    if c.load(Ordering::SeqCst) == 0 {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let nzb = body["nzb"].as_str().unwrap_or("");
                    if nzb.contains("dead@msg") {
                        Json(json!({"available":false,"reason":"missing-article","checked":3,"missing":1}))
                            .into_response()
                    } else {
                        Json(json!({"available":true,"checked":3,"present":3,"errors":0}))
                            .into_response()
                    }
                }),
            )
            .route(
                "/nzb/create/:key",
                post(|Path(key): Path<String>| async move {
                    Json(json!({"key":key,"files":[{"index":0,"name":"movie.mkv","length":1000,"segments":1}]}))
                }),
            )
            .route(
                "/nzb/stream",
                get(move |headers: HeaderMap| {
                    let mode = m.load(Ordering::SeqCst);
                    async move {
                        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
                        if range == Some("bytes=999999-") {
                            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                        }
                        let body = stream::unfold(0u8, move |step| async move {
                            match step {
                                0 => Some((
                                    Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from_static(
                                        b"0123456789",
                                    )),
                                    1,
                                )),
                                1 if mode == 0 => {
                                    std::future::pending::<()>().await;
                                    None
                                }
                                1 => {
                                    tokio::time::sleep(Duration::from_millis(40)).await;
                                    if mode == 2 {
                                        Some((Err(std::io::Error::other("upstream nntp failure")), 2))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            }
                        });
                        let mut resp = Response::builder()
                            .header(header::CONTENT_TYPE, "video/x-matroska")
                            .header(header::CONTENT_LENGTH, "1000");
                        if range.is_some() {
                            resp = resp
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::CONTENT_RANGE, "bytes 10-1009/1010");
                        }
                        resp.body(Body::from_stream(body)).unwrap()
                    }
                }),
            ),
    )
    .await;

    let path = std::env::temp_dir().join(format!(
        "usenet_badges_{}_{}.db",
        std::process::id(),
        rand::random::<u32>()
    ));
    let db = Arc::new(Db::open(&path).unwrap());
    let state = Arc::new(AppState::new(db.clone()));
    let base = serve(build_router(state.clone())).await;
    for (k, v) in [
        ("ADDON_BASE_URL", base.as_str()),
        ("ADDON_SHARED_SECRET", "testsecret"),
        ("REDIS_URL", ""),
        ("NZB_CHECK_API_KEY", ""),
        ("STREMIO_SERVER_URL", upstream.as_str()),
        ("PLAYBACK_MODE", "proxy"),
    ] {
        db.update_setting(k, v).unwrap();
    }
    state
        .cache
        .set_json(
            "",
            &keys::cinemeta("movie", "tt1000001"),
            &json!({"name":"Dune","year":"2021","imdbId":"tt1000001"}),
            3600,
        )
        .await;
    let urls: Vec<String> = NAMES
        .iter()
        .map(|n| format!("{}/{}", upstream, n))
        .collect();
    let results: Vec<SearchResult> = NAMES
        .iter()
        .enumerate()
        .map(|(i, n)| {
            serde_json::from_value(json!({
                "guid":format!("guid{}",i),
                "title":format!("Dune.2021.2160p.WEB-DL.H265-{}",n),
                "downloadUrl":urls[i],
                "size":1000,
                "fileName":format!("Dune.2021.2160p.WEB-DL.H265-{}",n),
                "indexer":"nzbgeek","age":i+1,"protocol":"usenet"
            }))
            .unwrap()
        })
        .collect();
    state
        .cache
        .set_json("", &keys::search("tt1000001", None, None), &results, 3600)
        .await;
    for (i, url) in urls.iter().enumerate() {
        state
            .cache
            .set_string("", &keys::nzb_token(&format!("abcd{}", i)), url, 600)
            .await;
    }
    Fixture {
        state,
        base,
        urls,
        media,
        checks,
    }
}

impl Fixture {
    fn hash(&self, i: usize) -> String {
        md5_hex(&self.urls[i])
    }
    fn failed(&self, i: usize) -> String {
        format!("usenet-rs:playback-failed:{}", self.hash(i))
    }
    async fn set(&self, key: &str, val: &str) {
        self.state.cache.set_string("", key, val, 600).await;
    }
    async fn failure(&self, i: usize) -> Option<String> {
        self.state.cache.get_string("", &self.failed(i)).await
    }
    async fn list(&self) -> Vec<Value> {
        let v: Value = reqwest::Client::new()
            .get(format!(
                "{}/testsecret/stream/movie/tt1000001.json",
                self.base
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["streams"].as_array().unwrap().clone()
    }
    async fn play(&self, i: usize, range: Option<&str>) -> reqwest::Response {
        let mut r = reqwest::Client::new().get(format!("{}/play/abcd{}", self.base, i));
        if let Some(range) = range {
            r = r.header(header::RANGE, range);
        }
        r.send().await.unwrap()
    }
}

fn find(list: &[Value], i: usize) -> Option<&Value> {
    list.iter().find(|s| {
        s["behaviorHints"]["filename"]
            .as_str()
            .unwrap_or("")
            .contains(NAMES[i])
    })
}

fn badge(list: &[Value], i: usize) -> bool {
    find(list, i).expect("release should be listed")["name"]
        .as_str()
        .unwrap()
        .contains('⚡')
}

const MISSING: &str = "This release is missing Usenet articles. Choose another release.";

#[tokio::test]
async fn lightning_only_marks_confirmed_or_played_releases() {
    let f = fixture().await;
    // Downloading only the NZB is not proof that the media plays.
    f.set(&keys::ready(&f.hash(0)), "1").await;
    f.set(&keys::availability(&f.hash(2)), "ok").await;
    f.set(&keys::availability(&f.hash(3)), "missing").await;
    f.set(&f.failed(4), MISSING).await;
    f.set(&keys::availability(&f.hash(4)), "ok").await;

    let list = f.list().await;
    assert_eq!(list.len(), 3);
    assert!(!badge(&list, 0));
    assert!(!badge(&list, 1));
    assert!(badge(&list, 2));
    assert!(find(&list, 3).is_none());
    assert!(find(&list, 4).is_none());
    let plain = find(&list, 0).unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(plain.contains("2160P"));

    let mut r = f.play(0, None).await;
    assert!(r.chunk().await.unwrap().is_some());
    drop(r);
    let list = f.list().await;
    assert!(badge(&list, 0));
    let marked = find(&list, 0).unwrap()["name"].as_str().unwrap();
    assert_eq!(marked.replace("⚡ ", ""), plain);
}

#[tokio::test]
async fn uncertain_failures_are_rechecked_and_permanent_ones_dropped() {
    let f = fixture().await;
    // Pre-seed the good releases' availability so that normal background checks
    // do not race with this test.
    for i in [2, 3, 4] {
        f.set(&keys::availability(&f.hash(i)), "ok").await;
    }
    f.set(&f.failed(0), "unknown legacy failure").await;
    f.set(&keys::availability(&f.hash(0)), "ok").await;
    f.set(
        &f.failed(1),
        "This release failed mid-stream (missing Usenet articles). Choose another release.",
    )
    .await;
    f.set(
        &f.failed(2),
        "This release contains corrupted Usenet data. Choose another release.",
    )
    .await;
    f.set(
        &f.failed(3),
        "This release has an unreadable RAR archive. Choose another release.",
    )
    .await;

    // Checker is down: uncertain releases stay demoted, without a badge.
    let list = f.list().await;
    assert_eq!(list.len(), 3);
    assert!(find(&list, 2).is_none() && find(&list, 3).is_none());
    assert!(!badge(&list, 0) && !badge(&list, 1));
    assert!(list[0]["behaviorHints"]["filename"]
        .as_str()
        .unwrap()
        .contains("fifth"));
    for s in &list[1..] {
        assert!(s["description"]
            .as_str()
            .unwrap()
            .starts_with("Previously failed to play"));
    }

    f.checks.store(1, Ordering::SeqCst);
    for i in [0, 1] {
        let v = usenetstreamer_rs::availability::recheck_failure(
            &f.state,
            "",
            &usenetstreamer_rs::availability::CheckTarget {
                hash: f.hash(i),
                download_url: f.urls[i].clone(),
                indexer: None,
            },
        )
        .await;
        // The background recheck may have completed first.
        let expected = if i == 0 { "ok" } else { "missing" };
        if !(i == 1 && v.is_none() && f.failure(1).await.as_deref() == Some(MISSING)) {
            assert_eq!(v, Some(expected));
        }
    }
    assert!(f.failure(0).await.is_none());
    let list = f.list().await;
    assert_eq!(list.len(), 2);
    assert!(badge(&list, 0));
    assert!(find(&list, 1).is_none());
    assert!(!find(&list, 0).unwrap()["description"]
        .as_str()
        .unwrap()
        .contains("Previously failed"));
}

#[tokio::test]
async fn listing_automatically_rechecks_uncertain_failure() {
    let f = fixture().await;
    f.checks.store(1, Ordering::SeqCst);
    for i in 0..5 {
        f.set(&keys::availability(&f.hash(i)), "ok").await;
    }
    f.set(&f.failed(0), "1").await;
    f.set(&f.failed(1), "1").await;
    let list = f.list().await;
    assert_eq!(list.len(), 5);
    for _ in 0..100 {
        if f.failure(0).await.is_none() && f.failure(1).await.as_deref() == Some(MISSING) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(f.failure(0).await.is_none());
    assert_eq!(f.failure(1).await.as_deref(), Some(MISSING));
    let list = f.list().await;
    assert_eq!(list.len(), 4);
    assert!(badge(&list, 0));
}

#[tokio::test]
async fn client_disconnect_and_seek_do_not_mark_failure_but_upstream_errors_do() {
    let f = fixture().await;
    f.checks.store(1, Ordering::SeqCst);

    // The player closes the connection before reading anything.
    let r = f.play(0, None).await;
    assert_eq!(r.status(), StatusCode::OK);
    drop(r);

    // The player reads part of the video, then seeks to another range.
    let mut r = f.play(0, None).await;
    assert_eq!(&r.chunk().await.unwrap().unwrap()[..], b"0123456789");
    let mut seek = f.play(0, Some("bytes=10-")).await;
    assert_eq!(seek.status(), StatusCode::PARTIAL_CONTENT);
    drop(r);
    assert_eq!(&seek.chunk().await.unwrap().unwrap()[..], b"0123456789");
    drop(seek);

    // Raw client that resets its socket mid-stream.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let addr = f.base.trim_start_matches("http://");
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /play/abcd0 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=10-\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 1024];
        assert!(socket.read(&mut buf).await.unwrap() > 0);
        socket.set_zero_linger().ok();
    }

    let r = f.play(0, Some("bytes=999999-")).await;
    assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let _ = r.bytes().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(f.failure(0).await.is_none());
    assert_eq!(f.list().await.len(), 5);

    // Upstream ends before Content-Length.
    f.media.store(1, Ordering::SeqCst);
    let _ = f.play(2, Some("bytes=10-")).await.bytes().await;
    // Upstream returns an error in the middle of the body.
    f.media.store(2, Ordering::SeqCst);
    let _ = f.play(3, None).await.bytes().await;
    for _ in 0..50 {
        if f.failure(2).await.is_some() && f.failure(3).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        f.failure(2).await.is_some(),
        "truncated upstream must be recorded"
    );
    assert!(
        f.failure(3).await.is_some(),
        "upstream error must be recorded"
    );
    assert!(f.failure(0).await.is_none());
}
