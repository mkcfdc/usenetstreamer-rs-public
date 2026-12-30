use usenetstreamer_rs::cli::{run_manage, ManageAction};
use usenetstreamer_rs::db::Db;
use usenetstreamer_rs::indexer::{file_matches_episode, normalize_title, title_contains_name};
use usenetstreamer_rs::release::{
    extract_guid_from_url, parse_release, parse_requested_id, resolution_rank,
};

#[test]
fn parses_imdb_and_tmdb_movie_and_series_ids() {
    let m = parse_requested_id("movie", "tt15239678.json");
    assert_eq!(m.id, "tt15239678");
    assert_eq!(m.season, None);

    let s = parse_requested_id("series", "tt0903747:2:5.json");
    assert_eq!(s.id, "tt0903747");
    assert_eq!(s.season, Some(2));
    assert_eq!(s.episode, Some(5));

    let t = parse_requested_id("series", "tmdb:1396:1:3");
    assert_eq!(t.id, "tmdb:1396");
    assert_eq!(t.season, Some(1));
    assert_eq!(t.episode, Some(3));
}

#[test]
fn parses_release_and_ranks_4k_first() {
    let r4k = parse_release(
        "Dune.Part.Two.2024.2160p.REMUX.DV.HDR10.TrueHD.7.1.HEVC-GRP",
        false,
    );
    assert_eq!(r4k.title, "Dune Part Two");
    assert_eq!(r4k.year.as_deref(), Some("2024"));
    assert_eq!(r4k.resolution, "4K");
    assert_eq!(r4k.source.as_deref(), Some("REMUX"));
    assert!(r4k.dolby_vision);
    assert!(r4k.hdr);
    assert_eq!(r4k.audio_channels.as_deref(), Some("7.1"));
    assert_eq!(r4k.group.as_deref(), Some("GRP"));

    let r1080 = parse_release("Breaking.Bad.S02E05.1080p.WEB-DL.DDP5.1.H264-NTb", true);
    assert_eq!(r1080.season, Some(2));
    assert_eq!(r1080.episode, Some(5));
    assert_eq!(r1080.resolution, "1080p");

    assert!(resolution_rank("4K") > resolution_rank("2K"));
    assert!(resolution_rank("2K") > resolution_rank("1080p"));
    assert!(resolution_rank("1080p") > resolution_rank("720p"));
    assert!(resolution_rank("720p") > resolution_rank("Unknown"));
}

#[test]
fn episode_matching_and_title_normalization_match_deno() {
    assert!(file_matches_episode(
        "Show.Name.S01E02.1080p.mkv",
        1,
        2,
        false
    ));
    assert!(file_matches_episode("Show.Name.1x02.720p.mkv", 1, 2, false));
    assert!(!file_matches_episode(
        "Show.Name.S01E20.1080p.mkv",
        1,
        2,
        false
    ));
    assert!(title_contains_name(
        "Dune.Part.Two.2024.2160p",
        "Dune: Part Two"
    ));
    assert_eq!(
        normalize_title("Dune.Part.Two.2024.2160p.REMUX.HEVC-GRP"),
        "dune part two 2024 grp"
    );
    assert_eq!(
        extract_guid_from_url("https://api.nzbplanet.net/details/abc123", false),
        "abc123"
    );
    assert_eq!(
        extract_guid_from_url("https://idx/api?t=get&guid=xyz789", false),
        "xyz789"
    );
}

#[test]
fn cli_manage_lifecycle() {
    let tmp = std::env::temp_dir().join(format!("usenetstreamer_cli_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let db = Db::open(&tmp).unwrap();
    run_manage(
        &db,
        ManageAction::Add {
            name: "NZBPlanet".into(),
            url: "https://api.nzbplanet.net".into(),
            api_key: "testkey".into(),
        },
    )
    .unwrap();
    let list = db.get_all_indexers();
    assert_eq!(list.len(), 1);
    run_manage(&db, ManageAction::Disable { id: list[0].id }).unwrap();
    assert_eq!(db.get_enabled_indexers().len(), 0);
    run_manage(&db, ManageAction::Enable { id: list[0].id }).unwrap();
    assert_eq!(db.get_enabled_indexers().len(), 1);
    run_manage(&db, ManageAction::Remove { id: list[0].id }).unwrap();
    assert_eq!(db.get_all_indexers().len(), 0);
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn resolution_grouping_matches_deno_filename_parser() {
    let cases = [
        ("Dune-Part Two 2024 UHD br dv-hdr dual hevc-d3g", "Unknown"),
        ("Dune.Part.Two.2024.NTSC.USA.DVD9-AndreMor", "480p"),
        ("Breaking.Bad.S01E01.HebSub.HDTV.XviD-FuzePacks", "480p"),
        ("Breaking.Bad.S01E01.DVDRip.XviD-ORPHEUS", "480p"),
        ("Breaking.Bad.S01E01.WEB-DL.x264", "480p"),
        (
            "BREAKING BAD - S01E01 - For iPod Touch, iPhone and PSP",
            "Unknown",
        ),
        ("Dune.Part.Two.2024.2160p.WEB-DL", "4K"),
    ];
    for (title, expected) in cases {
        assert_eq!(parse_release(title, false).resolution, expected, "{title}");
    }
    let langs = parse_release("Dune.Part.Two.2024.1080p.BluRay.Hindi.English", false).languages;
    assert!(langs.iter().any(|l| l == "Hindi"));
    assert!(langs.iter().any(|l| l == "English"));
}
