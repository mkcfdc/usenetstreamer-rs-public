use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use usenetstreamer_rs::{cache::keys, db::Db, http::build_router, indexer::SearchResult, AppState};

const VIDEO: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

#[derive(Default)]
struct Mock {
    sessions: HashSet<String>,
    creates: usize,
    downloads: usize,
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

async fn media(
    State(m): State<Arc<Mutex<Mock>>>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    if !m.lock().unwrap().sessions.contains(&q["key"]) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(range) = headers.get(header::RANGE) {
        let range = range.to_str().unwrap().strip_prefix("bytes=").unwrap();
        let (a, b) = range.split_once('-').unwrap();
        let start: usize = a.parse().unwrap();
        if start >= VIDEO.len() {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{}", VIDEO.len()))],
            )
                .into_response();
        }
        let end = if b.is_empty() {
            VIDEO.len() - 1
        } else {
            b.parse::<usize>().unwrap().min(VIDEO.len() - 1)
        };
        let part = &VIDEO[start..=end];
        return (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, "video/x-matroska".to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {}-{}/{}", start, end, VIDEO.len()),
                ),
                (header::CONTENT_LENGTH, part.len().to_string()),
            ],
            if method == Method::HEAD {
                Bytes::new()
            } else {
                Bytes::copy_from_slice(part)
            },
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "video/x-matroska"),
            (header::ACCEPT_RANGES, "bytes"),
        ],
        VIDEO,
    )
        .into_response()
}

fn assert_stremio_stream(s: &Value) {
    let sources = ["url", "ytId", "infoHash", "externalUrl"];
    assert_eq!(sources.iter().filter(|k| s.get(**k).is_some()).count(), 1);
    let u = url::Url::parse(s["url"].as_str().unwrap()).unwrap();
    assert!(matches!(u.scheme(), "http" | "https"));
    assert!(s["name"].is_string());
    assert!(s["title"].is_string());
    let h = s["behaviorHints"].as_object().unwrap();
    assert!(h["bingeGroup"].is_string());
    assert!(h["notWebReady"].is_boolean());
    assert!(h["filename"].is_string());
    assert!(h["videoSize"].is_u64());
    assert!(s.get("nzbUrl").is_none());
    assert!(s.get("servers").is_none());
}

#[tokio::test]
async fn private_streams_play_with_redirect_proxy_and_range() {
    let mock = Arc::new(Mutex::new(Mock::default()));
    let m1 = mock.clone();
    let m2 = mock.clone();
    let upstream = serve(
        Router::new()
            .route(
                "/release.nzb",
                get(move || {
                    let m = m1.clone();
                    async move {
                        m.lock().unwrap().downloads += 1;
                        "<nzb><file/></nzb>"
                    }
                }),
            )
            .route(
                "/nzb/create/:key",
                post(move |Path(key): Path<String>, body: Bytes| {
                    let m = m2.clone();
                    async move {
                        assert_eq!(&body[..], b"<nzb><file/></nzb>");
                        let mut m = m.lock().unwrap();
                        m.creates += 1;
                        m.sessions.insert(key.clone());
                        Json(json!({"key":key,"files":[{"index":0,"name":"movie.mkv"}]}))
                    }
                }),
            )
            .route("/nzb/stream", get(media).with_state(mock.clone())),
    )
    .await;

    let path = std::env::temp_dir().join(format!("usenet_play_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    let state = Arc::new(AppState::new(db.clone()));
    let base = serve(build_router(state.clone())).await;
    for (k, v) in [
        ("ADDON_BASE_URL", base.as_str()),
        ("ADDON_SHARED_SECRET", "testsecret"),
        ("REDIS_URL", ""),
        ("NZB_CHECK_API_KEY", ""),
        ("STREMIO_SERVER_URL", upstream.as_str()),
        ("STREMIO_SERVER_PUBLIC_URL", "https://media.example:12470"),
        ("PLAYBACK_MODE", "redirect"),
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
    let result: SearchResult = serde_json::from_value(json!({
        "guid":"guid1","title":"Dune.2021.2160p.WEB-DL.H265-GRP",
        "downloadUrl":format!("{}/release.nzb?apikey=PRIVATE",upstream),
        "size":1000,"fileName":"Dune.2021.2160p.WEB-DL.H265-GRP",
        "indexer":"nzbgeek","age":1,"protocol":"usenet"
    }))
    .unwrap();
    state
        .cache
        .set_json(
            "",
            &keys::search("tt1000001", None, None),
            &vec![result],
            3600,
        )
        .await;

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response: Value = client
        .get(format!("{}/testsecret/stream/movie/tt1000001.json", base))
        .header("Host", "addon.example")
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s = &response["streams"][0];
    assert_stremio_stream(s);
    let public = s["url"].as_str().unwrap();
    assert!(public.starts_with("https://addon.example/play/"));
    assert!(!response.to_string().contains("PRIVATE"));
    assert_eq!(s["behaviorHints"]["bingeGroup"], "nzb-2160P");
    let token = public.rsplit('/').next().unwrap();
    let play = format!("{}/play/{}", base, token);

    let r = client.get(&play).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    assert!(r.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .starts_with("https://media.example:12470/nzb/stream?key="));

    db.update_setting("PLAYBACK_MODE", "proxy").unwrap();
    for (range, expected) in [("bytes=0-3", &VIDEO[0..4]), ("bytes=18-21", &VIDEO[18..22])] {
        let r = client
            .get(&play)
            .header(header::RANGE, range)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "video/x-matroska");
        assert_eq!(&r.bytes().await.unwrap()[..], expected);
    }
    let r = client.head(&play).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = client
        .get(&play)
        .header(header::RANGE, "bytes=999-")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(mock.lock().unwrap().creates, 1);

    // Streaming server restart: recreate the session and continue.
    mock.lock().unwrap().sessions.clear();
    let r = client
        .get(&play)
        .header(header::RANGE, "bytes=30-")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&r.bytes().await.unwrap()[..], &VIDEO[30..]);
    assert_eq!(mock.lock().unwrap().creates, 2);

    mock.lock().unwrap().sessions.clear();
    db.update_setting("PLAYBACK_MODE", "redirect").unwrap();
    let r = client.get(&play).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(mock.lock().unwrap().creates, 3);
    // NZB body caching avoids re-downloading the same NZB on every session recreation.
    assert!(mock.lock().unwrap().downloads <= 2);

    assert_eq!(
        client
            .get(format!("{}/play/zz", base))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .get(format!("{}/play/abcd", base))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn unplayable_releases_return_failure_video_and_sort_last() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let upstream = serve(
        Router::new()
            .route("/release.nzb", get(|| async { "<nzb><file/></nzb>" }))
            .route(
                "/nzb/create/:key",
                post(|Path(key): Path<String>| async move {
                    Json(json!({"key":key,"files":[{"index":0,"name":"movie.mkv"}]}))
                }),
            )
            .route(
                "/nzb/stream",
                get(move || {
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::BAD_GATEWAY,
                            [("x-nzb-error", "missing-article")],
                            "nntp article not found (430 No Such Article)",
                        )
                    }
                }),
            ),
    )
    .await;
    let path = std::env::temp_dir().join(format!("usenet_play_failure_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    let state = Arc::new(AppState::new(db.clone()));
    let base = serve(build_router(state.clone())).await;
    for (k, v) in [
        ("ADDON_BASE_URL", base.as_str()),
        ("ADDON_SHARED_SECRET", "testsecret"),
        ("REDIS_URL", ""),
        ("NZB_CHECK_API_KEY", ""),
        ("STREMIO_SERVER_URL", upstream.as_str()),
        ("STREMIO_SERVER_PUBLIC_URL", "https://media.example:12470"),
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
    let results: Vec<SearchResult> = (0..3)
        .map(|i| {
            serde_json::from_value(json!({
                "guid":format!("guid{}",i),
                "title":format!("Dune.2021.2160p.WEB-DL.H265-GRP{}",i),
                "downloadUrl":format!("{}/release.nzb?id={}",upstream,i),
                "size":1000,
                "fileName":format!("Dune.2021.2160p.WEB-DL.H265-GRP{}",i),
                "indexer":"nzbgeek","age":i+1,"protocol":"usenet"
            }))
            .unwrap()
        })
        .collect();
    state
        .cache
        .set_json("", &keys::search("tt1000001", None, None), &results, 3600)
        .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let list_url = format!("{}/testsecret/stream/movie/tt1000001.json", base);
    let list: Value = client
        .get(&list_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["streams"].as_array().unwrap().len(), 3);

    for (i, mode) in [(0, "proxy"), (1, "redirect")] {
        db.update_setting("PLAYBACK_MODE", mode).unwrap();
        let url = list["streams"][i]["url"].as_str().unwrap();
        let token = url.rsplit('/').next().unwrap();
        let play = format!("{}/play/{}", base, token);
        let r = client.get(&play).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp4");
        assert!(r.headers()["x-nzbdav-failure"]
            .to_str()
            .unwrap()
            .contains("missing Usenet articles"));
        let body = r.bytes().await.unwrap();
        assert_eq!(&body[4..8], b"ftyp");

        let before = requests.load(Ordering::SeqCst);
        let r = client
            .get(&play)
            .header(header::RANGE, "bytes=0-15")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.bytes().await.unwrap().len(), 16);
        let r = client.head(&play).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().contains_key("x-nzbdav-failure"));
        assert_eq!(requests.load(Ordering::SeqCst), before);
    }
    let list: Value = client
        .get(&list_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["streams"][0]["behaviorHints"]["filename"]
        .as_str()
        .unwrap()
        .ends_with("GRP2"));
    for i in 1..3 {
        assert!(list["streams"][i]["title"]
            .as_str()
            .unwrap()
            .starts_with("Previously failed to play"));
    }
    let _ = std::fs::remove_file(path);
}
