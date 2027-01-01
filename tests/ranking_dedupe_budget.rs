use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::net::TcpListener;
use usenetstreamer_rs::{
    db::{ApiRequestKind, BudgetKey, Db},
    http::build_router,
    indexer::{dedupe_key, filter_and_dedupe, SearchOptions, SearchResult},
    release::{
        detect_device_profile, hdr_tier, parse_release, resolution_rank_for_profile, score_release,
        DeviceProfile, HdrTier, ScoreInput,
    },
    AppState,
};

fn make_result(
    title: &str,
    indexer: &str,
    url: &str,
    guid: &str,
    size: u64,
    age: i64,
) -> SearchResult {
    SearchResult {
        guid: Some(guid.into()),
        title: title.into(),
        download_url: url.into(),
        size,
        file_name: Some(title.into()),
        indexer: Some(indexer.into()),
        age,
        grabs: Some(10),
        protocol: Some("usenet".into()),
        alternates: Vec::new(),
    }
}

#[test]
fn parser_detects_broader_dv_cam_bit_depth_and_audio_list() {
    let dv_space = parse_release(
        "Movie.2024.2160p.WEB-DL.Dolby Vision.DDP5.1.H265-GRP",
        false,
    );
    assert!(dv_space.dolby_vision);
    assert!(!dv_space.hdr);
    assert_eq!(hdr_tier(&dv_space), HdrTier::DvOnly);
    assert_eq!(dv_space.audio_codecs, vec!["DDP"]);

    let dv_hdr = parse_release(
        "Movie.2024.2160p.BluRay.REMUX.Dolby-Vision.HDR10.TrueHD.Atmos.AC3.HEVC-GRP",
        false,
    );
    assert!(dv_hdr.dolby_vision);
    assert!(dv_hdr.hdr);
    assert_eq!(hdr_tier(&dv_hdr), HdrTier::DvWithHdr);
    assert_eq!(dv_hdr.bit_depth, Some(10));
    assert_eq!(dv_hdr.audio_codecs, vec!["TRUEHD", "ATMOS", "AC3"]);

    let cam = parse_release("Movie.2024.1080p.HDCAM.x264-GRP", false);
    assert!(cam.is_cam);
    let ts_rip = parse_release("Movie.2024.HDTS.x264-GRP", false);
    assert!(ts_rip.is_cam);
    let scr = parse_release("Movie.2024.DVDSCR.XviD-GRP", false);
    assert!(scr.is_cam);

    // .ts container extension must NOT trigger CAM/TS detection
    let clean_ts = parse_release("Show.S01E01.1080p.WEB-DL.DD+5.1.H264-NTb.ts", true);
    assert!(!clean_ts.is_cam);
    assert_eq!(clean_ts.audio_codecs, vec!["DD+"]);

    let hi10 = parse_release("Anime.S01E01.1080p.BluRay.10-bit.x264.FLAC-GRP", true);
    assert_eq!(hi10.bit_depth, Some(10));
    assert_eq!(hi10.audio_codecs, vec!["FLAC"]);
}

#[test]
fn dedupe_keeps_distinct_resolutions_and_retains_alternates_and_old_cache_compat() {
    let opts = SearchOptions {
        imdb_id: Some("tt15239678".into()),
        tvdb_id: None,
        tmdb_id: None,
        name: Some("Dune Part Two".into()),
        year: Some("2024".into()),
        media_type: "movie".into(),
        limit: 50,
        season: None,
        episode: None,
    };

    let raw = vec![
        make_result(
            "Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.HEVC-GRP",
            "NZBGeek",
            "https://geek/dl/1",
            "g1",
            70_000_000_000,
            5,
        ),
        // Same release on another indexer (different punctuation) -> should merge as alternate
        make_result(
            "Dune Part Two 2024 2160p REMUX DV HDR10 HEVC-GRP",
            "NZBPlanet",
            "https://planet/dl/1",
            "p1",
            69_500_000_000,
            5,
        ),
        // Same release on a third indexer
        make_result(
            "Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.HEVC-GRP.nzb",
            "DrunkenSlug",
            "https://slug/dl/1",
            "s1",
            69_000_000_000,
            5,
        ),
        // Distinct 2160p SDR/HDR10 (non-DV) from same group -> must stay separate
        make_result(
            "Dune.Part.Two.2024.2160p.WEB-DL.HDR10.HEVC-GRP",
            "NZBGeek",
            "https://geek/dl/2",
            "g2",
            22_000_000_000,
            5,
        ),
        // Distinct 1080p from same group -> must stay separate
        make_result(
            "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H264-GRP",
            "NZBGeek",
            "https://geek/dl/3",
            "g3",
            8_000_000_000,
            5,
        ),
        // Distinct 720p from same group -> must stay separate
        make_result(
            "Dune.Part.Two.2024.720p.WEB-DL.AAC.H264-GRP",
            "NZBPlanet",
            "https://planet/dl/4",
            "p4",
            3_500_000_000,
            5,
        ),
    ];

    assert_ne!(
        dedupe_key("Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.HEVC-GRP"),
        dedupe_key("Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H264-GRP")
    );
    assert_eq!(
        dedupe_key("Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.HEVC-GRP"),
        dedupe_key("Dune Part Two 2024 2160p REMUX DV HDR10 HEVC-GRP.nzb")
    );

    let deduped = filter_and_dedupe(raw, &opts, false, false);
    assert_eq!(
        deduped.len(),
        4,
        "expected 4 distinct releases, got {:?}",
        deduped
    );

    let remux = deduped
        .iter()
        .find(|r| r.title.contains("REMUX"))
        .expect("remux present");
    assert_eq!(remux.download_url, "https://geek/dl/1");
    assert_eq!(remux.alternates.len(), 2);
    assert!(remux
        .alternates
        .iter()
        .any(|a| a.download_url == "https://planet/dl/1"));
    assert!(remux
        .alternates
        .iter()
        .any(|a| a.download_url == "https://slug/dl/1"));

    // Backward compatibility with legacy Redis JSON lacking `alternates`
    let legacy_json = r#"[{
        "guid":"old1",
        "title":"Old.Movie.2020.1080p.WEB-DL.H264-GRP",
        "downloadUrl":"https://idx/dl/old1",
        "size":4000000000,
        "fileName":"Old.Movie.2020.1080p.WEB-DL.H264-GRP.mkv",
        "indexer":"NZBGeek",
        "age":10,
        "grabs":5,
        "protocol":"usenet"
    }]"#;
    let parsed: Vec<SearchResult> = serde_json::from_str(legacy_json).expect("legacy cache parses");
    assert_eq!(parsed.len(), 1);
    assert!(parsed[0].alternates.is_empty());
}

#[test]
fn compatibility_ranking_orders_default_and_roku_profiles_correctly() {
    let mut hdrs = HeaderMap::new();
    assert_eq!(detect_device_profile(None, &hdrs), DeviceProfile::Default);
    assert_eq!(
        detect_device_profile(Some("device=roku"), &hdrs),
        DeviceProfile::Roku
    );
    hdrs.insert("x-device-profile", HeaderValue::from_static("Roku"));
    assert_eq!(detect_device_profile(None, &hdrs), DeviceProfile::Roku);

    let mut ua_hdrs = HeaderMap::new();
    ua_hdrs.insert(
        "user-agent",
        HeaderValue::from_static("Roku-Stremio/0.1.20"),
    );
    assert_eq!(detect_device_profile(None, &ua_hdrs), DeviceProfile::Roku);

    // Resolution priority per profile
    assert!(
        resolution_rank_for_profile(DeviceProfile::Default, "4K")
            > resolution_rank_for_profile(DeviceProfile::Default, "1080p")
    );
    assert!(
        resolution_rank_for_profile(DeviceProfile::Roku, "720p")
            > resolution_rank_for_profile(DeviceProfile::Roku, "1080p")
    );
    assert!(
        resolution_rank_for_profile(DeviceProfile::Roku, "1080p")
            > resolution_rank_for_profile(DeviceProfile::Roku, "4K")
    );

    // Default profile within 4K: verified non-DV > unchecked non-DV > DV+HDR > DV-only > CAM
    let non_dv = parse_release("Movie.2024.2160p.WEB-DL.HDR10.HEVC-GRP", false);
    let dv_hdr = parse_release("Movie.2024.2160p.WEB-DL.DV.HDR10.HEVC-GRP", false);
    let dv_only = parse_release("Movie.2024.2160p.WEB-DL.DV.HEVC-GRP", false);
    let cam = parse_release("Movie.2024.2160p.HDCAM.HEVC-GRP", false);

    let s_non_dv_v = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &non_dv,
            verified: true,
            pending_failure: false,
        },
    );
    let s_non_dv = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &non_dv,
            verified: false,
            pending_failure: false,
        },
    );
    let s_dv_hdr_v = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &dv_hdr,
            verified: true,
            pending_failure: false,
        },
    );
    let s_dv_hdr = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &dv_hdr,
            verified: false,
            pending_failure: false,
        },
    );
    let s_dv_only = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &dv_only,
            verified: false,
            pending_failure: false,
        },
    );
    let s_cam = score_release(
        DeviceProfile::Default,
        &ScoreInput {
            parsed: &cam,
            verified: false,
            pending_failure: false,
        },
    );
    assert!(s_non_dv_v > s_non_dv);
    assert!(s_non_dv > s_dv_hdr_v);
    assert!(s_dv_hdr_v > s_dv_hdr);
    assert!(s_dv_hdr > s_dv_only);
    assert!(s_dv_only > s_cam);

    // Roku profile within 1080p: H.264 8-bit DDP > HEVC DDP > DTS-only > H.264 10-bit
    let h264_ddp = parse_release("Movie.2024.1080p.WEB-DL.DDP5.1.H264-GRP", false);
    let hevc_ddp = parse_release("Movie.2024.1080p.WEB-DL.DDP5.1.HEVC-GRP", false);
    let h264_dts = parse_release("Movie.2024.1080p.BluRay.DTS-HD.MA.H264-GRP", false);
    let h264_10b = parse_release("Movie.2024.1080p.BluRay.10bit.AAC.x264-GRP", false);

    let r_h264 = score_release(
        DeviceProfile::Roku,
        &ScoreInput {
            parsed: &h264_ddp,
            verified: false,
            pending_failure: false,
        },
    );
    let r_hevc = score_release(
        DeviceProfile::Roku,
        &ScoreInput {
            parsed: &hevc_ddp,
            verified: false,
            pending_failure: false,
        },
    );
    let r_dts = score_release(
        DeviceProfile::Roku,
        &ScoreInput {
            parsed: &h264_dts,
            verified: false,
            pending_failure: false,
        },
    );
    let r_10b = score_release(
        DeviceProfile::Roku,
        &ScoreInput {
            parsed: &h264_10b,
            verified: false,
            pending_failure: false,
        },
    );
    assert!(r_h264 > r_hevc);
    assert!(r_hevc > r_10b);
    assert!(r_10b > r_dts);
}

#[test]
fn api_budget_enforces_user_reserve_rolling_24h_window_and_atomic_reservation() {
    let tmp = std::env::temp_dir().join(format!(
        "usenetstreamer_api_budget_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&tmp);
    let db = Arc::new(Db::open(&tmp).unwrap());
    let id = db
        .add_indexer("MockGeek", "https://mock.geek", "key")
        .unwrap();
    db.update_setting("INDEXER_API_DAILY_LIMITS", "MockGeek=6")
        .unwrap();
    db.update_setting("INDEXER_API_USER_RESERVE", "2").unwrap();
    let idx = db
        .get_all_indexers()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    let key = BudgetKey::indexer(&idx);

    let t0 = 1_800_000_000i64;
    // Background API requests can use 4 of 6 (leaving 2 reserved for user requests).
    for i in 0..4 {
        db.reserve_indexer_api_at(&key, ApiRequestKind::Background, t0 + i)
            .expect("background within non-reserved quota");
    }
    let err = db
        .reserve_indexer_api_at(&key, ApiRequestKind::Background, t0 + 10)
        .unwrap_err();
    assert_eq!(err, "indexer-api-user-reserve");

    // User requests can still claim the final 2 reserved slots.
    db.reserve_indexer_api_at(&key, ApiRequestKind::User, t0 + 11)
        .expect("user slot 5");
    db.reserve_indexer_api_at(&key, ApiRequestKind::User, t0 + 12)
        .expect("user slot 6");
    let err2 = db
        .reserve_indexer_api_at(&key, ApiRequestKind::User, t0 + 13)
        .unwrap_err();
    assert_eq!(err2, "indexer-api-limit");

    // Rolling 24-hour window: after 86,401 seconds past t0, the earliest timestamp expires.
    db.reserve_indexer_api_at(&key, ApiRequestKind::User, t0 + 86_401)
        .expect("rolling window frees expired slot");

    // Atomic concurrency check on a second indexer with limit 5.
    let id2 = db
        .add_indexer("RaceIdx", "https://race.idx", "key")
        .unwrap();
    db.update_setting("INDEXER_API_DAILY_LIMITS", "MockGeek=6,RaceIdx=5")
        .unwrap();
    let idx2 = db
        .get_all_indexers()
        .into_iter()
        .find(|i| i.id == id2)
        .unwrap();
    let key2 = BudgetKey::indexer(&idx2);

    let mut handles = Vec::new();
    for _ in 0..12 {
        let db_c = db.clone();
        let k_c = key2.clone();
        handles.push(std::thread::spawn(move || {
            db_c.reserve_indexer_api(&k_c, ApiRequestKind::User).is_ok()
        }));
    }
    let ok_count = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|&ok| ok)
        .count();
    assert_eq!(ok_count, 5, "atomic reservation must allow exactly 5 of 12");

    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test]
async fn end_to_end_ranking_alternates_check_order_and_search_budget_blocking() {
    let tmp = std::env::temp_dir().join(format!(
        "usenetstreamer_e2e_rank_{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&tmp);
    let db = Arc::new(Db::open(&tmp).unwrap());

    let checked_titles: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let checked_titles_srv = checked_titles.clone();
    let search_hits = Arc::new(AtomicUsize::new(0));
    let search_hits_srv = search_hits.clone();

    // Mock streaming server (/nzb/check) + mock Newznab indexer (/api + /dl/:id)
    let mock_app = Router::new()
        .route(
            "/nzb/check",
            post({
                move |Json(body): Json<Value>| {
                    let checked = checked_titles_srv.clone();
                    async move {
                        let nzb = body.get("nzb").and_then(|v| v.as_str()).unwrap_or("");
                        checked.lock().unwrap().push(nzb.to_string());
                        Json(json!({ "available": true, "checked": 1, "errors": 0 }))
                    }
                }
            }),
        )
        .route(
            "/dl/:tag",
            get(
                |axum::extract::Path(tag): axum::extract::Path<String>| async move {
                    format!("<nzb><file subject=\"{}\"/></nzb>", tag)
                },
            ),
        )
        .route(
            "/api",
            get(move |State(hits): State<Arc<AtomicUsize>>| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "channel": { "item": [] } }))
            }),
        )
        .with_state(search_hits_srv);

    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_base = format!("http://{}", mock_addr);
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    db.update_setting("ADDON_SHARED_SECRET", "secret123")
        .unwrap();
    db.update_setting("ADDON_BASE_URL", "http://127.0.0.1:7000")
        .unwrap();
    db.update_setting("REDIS_URL", "redis://127.0.0.1:1")
        .unwrap(); // L1 memory fallback
    db.update_setting("INDEXING_METHOD", "direct").unwrap();
    db.update_setting("STREMIO_SERVER_URL", &mock_base).unwrap();
    db.update_setting("INDEXER_API_DAILY_LIMITS", "CapIdx=1")
        .unwrap();
    db.add_indexer("CapIdx", &mock_base, "apikey1").unwrap();

    let state = Arc::new(AppState::new(db.clone()));
    let cfg = state.cfg.clone();
    let cache = state.cache.clone();

    // Seed metadata and cached search results for tt0241527 (no live indexer call).
    let redis_url = cfg.redis_url();
    cache
        .set_json(
            &redis_url,
            "cinemeta:movie:tt0241527",
            &json!({ "name": "Harry Potter and the Sorcerer's Stone", "year": "2001", "imdbId": "tt0241527" }),
            3600,
        )
        .await;

    let mut primary_with_alt = make_result(
        "Harry.Potter.and.the.Sorcerers.Stone.2001.1080p.WEB-DL.DDP5.1.H264-GRP",
        "NZBGeek",
        &format!("{}/dl/dead-primary", mock_base),
        "g-dead",
        8_000_000_000,
        10,
    );
    primary_with_alt
        .alternates
        .push(usenetstreamer_rs::indexer::AlternateCopy {
            guid: Some("p-alive".into()),
            download_url: format!("{}/dl/alive-alt", mock_base),
            size: 7_900_000_000,
            file_name: Some(primary_with_alt.title.clone()),
            indexer: Some("NZBPlanet".into()),
            age: 10,
            grabs: Some(8),
        });

    let cached_results = vec![
        make_result(
            "Harry.Potter.and.the.Sorcerers.Stone.2001.2160p.WEB-DL.DV.HEVC-GRP",
            "NZBGeek",
            &format!("{}/dl/4k-dv-only", mock_base),
            "g-dv-only",
            25_000_000_000,
            2,
        ),
        make_result(
            "Harry.Potter.and.the.Sorcerers.Stone.2001.2160p.WEB-DL.DV.HDR10.HEVC-GRP",
            "NZBGeek",
            &format!("{}/dl/4k-dv-hdr", mock_base),
            "g-dv-hdr",
            24_000_000_000,
            3,
        ),
        make_result(
            "Harry.Potter.and.the.Sorcerers.Stone.2001.2160p.WEB-DL.HDR10.HEVC-GRP",
            "NZBGeek",
            &format!("{}/dl/4k-non-dv", mock_base),
            "g-non-dv",
            23_000_000_000,
            4,
        ),
        primary_with_alt,
        make_result(
            "Harry.Potter.and.the.Sorcerers.Stone.2001.720p.BluRay.AAC.H264-GRP",
            "NZBPlanet",
            &format!("{}/dl/720p-h264", mock_base),
            "p-720p",
            4_000_000_000,
            5,
        ),
    ];

    // Mark the primary 1080p copy as missing so the alternate from NZBPlanet must be promoted.
    let dead_hash = usenetstreamer_rs::cache::md5_hex(&format!("{}/dl/dead-primary", mock_base));
    cache
        .set_string(
            &redis_url,
            &usenetstreamer_rs::cache::keys::availability(&dead_hash),
            "missing",
            3600,
        )
        .await;
    cache
        .set_json(&redis_url, "search:tt0241527", &cached_results, 3600)
        .await;

    let app = build_router(state.clone());
    let srv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(srv_listener, app).await;
    });

    let client = reqwest::Client::new();

    // 1. Default profile: 4K non-DV first, then 4K DV+HDR, then 4K DV-only, then 1080p (promoted alternate from NZBPlanet), then 720p.
    let resp: Value = client
        .get(format!(
            "http://{}/secret123/stream/movie/tt0241527.json",
            srv_addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let all_streams = resp["streams"].as_array().unwrap();
    assert_eq!(all_streams.len(), 7);
    for (i, s) in all_streams.iter().enumerate() {
        if s["description"]
            .as_str()
            .unwrap()
            .starts_with("HDR10 (DV removed)")
        {
            assert!(i > 0);
            assert!(["nzb-4K-DV", "nzb-4K-DV-HDR10"].contains(
                &all_streams[i - 1]["behaviorHints"]["bingeGroup"]
                    .as_str()
                    .unwrap()
            ));
            assert_eq!(s["behaviorHints"]["bingeGroup"], "nzb-4K-HDR10");
        }
    }
    let streams: Vec<Value> = all_streams
        .iter()
        .filter(|s| {
            !s["description"]
                .as_str()
                .unwrap()
                .starts_with("HDR10 (DV removed)")
        })
        .cloned()
        .collect();
    assert_eq!(streams.len(), 5);
    let groups: Vec<&str> = streams
        .iter()
        .map(|s| s["behaviorHints"]["bingeGroup"].as_str().unwrap())
        .collect();
    assert_eq!(
        groups,
        [
            "nzb-4K-HDR10",
            "nzb-4K-DV-HDR10",
            "nzb-4K-DV",
            "nzb-1080p-SDR",
            "nzb-720p-SDR"
        ]
    );
    let titles: Vec<&str> = streams
        .iter()
        .map(|s| s["description"].as_str().unwrap())
        .collect();
    assert!(
        titles[0].contains("HDR") && !titles[0].contains("DV"),
        "first 4K should be non-DV: {}",
        titles[0]
    );
    assert!(
        titles[1].contains("DV HDR"),
        "second 4K should be DV HDR: {}",
        titles[1]
    );
    assert!(
        titles[2].contains("DV") && !titles[2].contains("DV HDR"),
        "third 4K should be DV-only: {}",
        titles[2]
    );
    assert!(
        titles[3].contains("NZBPlanet"),
        "dead NZBGeek 1080p should promote NZBPlanet alternate: {}",
        titles[3]
    );
    assert!(streams[4]["name"].as_str().unwrap().contains("720P"));

    // 2. Roku profile: 720p first, then 1080p, then 4K (non-DV -> DV HDR -> DV-only).
    let roku_resp: Value = client
        .get(format!(
            "http://{}/secret123/stream/movie/tt0241527.json?device=roku",
            srv_addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r_streams = roku_resp["streams"].as_array().unwrap();
    assert_eq!(r_streams.len(), 5);
    assert!(r_streams[0]["name"].as_str().unwrap().contains("720P"));
    assert!(r_streams[1]["name"].as_str().unwrap().contains("1080P"));
    assert!(r_streams[2]["name"].as_str().unwrap().contains("2160P"));

    // 3. Search API budget blocking against mock indexer (limit = 1).
    cache
        .set_json(
            &redis_url,
            "cinemeta:movie:tt9999991",
            &json!({ "name": "Budget Movie One", "year": "2024", "imdbId": "tt9999991" }),
            3600,
        )
        .await;
    cache
        .set_json(
            &redis_url,
            "cinemeta:movie:tt9999992",
            &json!({ "name": "Budget Movie Two", "year": "2024", "imdbId": "tt9999992" }),
            3600,
        )
        .await;
    let _ = client
        .get(format!(
            "http://{}/secret123/stream/movie/tt9999991.json",
            srv_addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(search_hits.load(Ordering::SeqCst), 1);

    // Second uncached movie search must be blocked by the per-indexer API limit (hits stays 1).
    let _ = client
        .get(format!(
            "http://{}/secret123/stream/movie/tt9999992.json",
            srv_addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        search_hits.load(Ordering::SeqCst),
        1,
        "second search must not hit capped indexer"
    );

    // 4. /api/config exposes rankingTable
    let cfg_resp: Value = client
        .get(format!("http://{}/api/config", srv_addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cfg_resp["rankingTable"]["weights"].is_array());

    let _ = std::fs::remove_file(&tmp);
}
