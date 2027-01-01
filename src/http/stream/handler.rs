//! Build and return Stremio streams for selected releases.

use crate::cache::{generate_opaque_token, keys, md5_hex, NZB_TOKEN_TTL_SEC, STREAM_TTL_SEC};
use crate::config::SearchProvider;
use crate::http::check_maintenance;
use crate::nzbcheck::{check_nzb_batch, NzbCheckItem};
use crate::release::{
    extract_guid_from_url, format_video_card, parse_release, parse_requested_id, resolution_icon,
    resolution_label, resolution_rank, CardOptions,
};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

use super::*;

pub async fn stream_handler(
    State(state): State<Arc<AppState>>,
    Path((api_key, media_type, encoded_params)): Path<(String, String, String)>,
    ext: axum::http::Extensions,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(resp) = check_maintenance(&state) {
        return resp;
    }
    if api_key != state.cfg.addon_shared_secret() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }
    if media_type != "movie" && media_type != "series" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid media type" })),
        )
            .into_response();
    }

    let decoded = percent_encoding::percent_decode_str(&encoded_params)
        .decode_utf8_lossy()
        .trim_end_matches(".json")
        .to_string();

    let req_info = parse_requested_id(&media_type, &decoded);
    if req_info.id.is_empty() {
        return Json(json!({ "streams": [] })).into_response();
    }

    let Some((results, redis_url, search_key)) =
        find_releases(&state, &media_type, &req_info).await
    else {
        return Json(json!({ "streams": [] })).into_response();
    };

    let is_hydra = state.cfg.search_provider() == SearchProvider::Hydra;
    let mut check_items = Vec::with_capacity(results.len());
    let mut valid = Vec::with_capacity(results.len());
    for r in results {
        let Some(ref idx) = r.indexer else { continue };
        let Some(ref raw_guid) = r.guid else { continue };
        if idx.is_empty() || raw_guid.is_empty() {
            continue;
        }
        let guid = extract_guid_from_url(raw_guid, is_hydra);
        check_items.push(NzbCheckItem {
            source_indexer: idx.clone(),
            file_id: guid.clone(),
        });
        valid.push((r, guid));
    }

    let check_start = std::time::Instant::now();
    let check_budget =
        crate::http::trace::remaining(7200).min(std::time::Duration::from_millis(1000));
    let nzb_data = tokio::time::timeout(
        check_budget,
        check_nzb_batch(&state.http, &state.cfg, &state.cache, &check_items),
    )
    .await
    .unwrap_or_else(|_| {
        tracing::warn!("[NzbCheck] deadline exceeded; returning unchecked results");
        HashMap::new()
    });
    crate::http::trace::nzbcheck(check_start.elapsed().as_millis() as u64);

    let is_series = media_type == "series";
    let mut grouped: HashMap<&'static str, Vec<RankedCandidate>> = HashMap::new();
    for (r, guid) in valid {
        let idx_name = r.indexer.as_deref().unwrap_or("Usenet");
        let ck = format!("{}:{}", idx_name.to_ascii_lowercase(), guid);
        let status = nzb_data.get(&ck);
        if status.and_then(|s| s.is_complete) == Some(false) {
            continue;
        }
        let detected = crate::release::detect_resolution(&r.title);
        let candidate = RankedCandidate {
            result: r,
            extracted_guid: guid,
            is_complete: status.and_then(|s| s.is_complete),
        };
        if let Some(group) = grouped.get_mut(detected) {
            group.push(candidate);
        } else {
            grouped.insert(detected, vec![candidate]);
        }
    }

    // 4K-first sort (matching Deno master): 4K > 2K > 1080p > 720p > Unknown.
    let mut sorted_resolutions: Vec<&'static str> = grouped.keys().copied().collect();
    sorted_resolutions.sort_by(|a, b| {
        resolution_rank(b)
            .cmp(&resolution_rank(a))
            .then_with(|| a.cmp(b))
    });

    // Behind the HTTPS reverse proxy, keep NZB links on the same HTTPS origin.
    // Direct requests retain the configured LAN address used by stremio-rs.
    let addon_base = crate::http::external_origin(&ext, &uri, &headers)
        .map(|o| o.base())
        .unwrap_or_else(|| state.cfg.addon_base_url());
    let official_compat = state.cfg.official_server_compat();
    let compat_servers = if official_compat {
        let urls = state.db.get_active_nntp_server_urls();
        if urls.is_empty() {
            None
        } else {
            Some(urls)
        }
    } else {
        None
    };

    let mut groups = Vec::with_capacity(sorted_resolutions.len());
    for res in sorted_resolutions {
        let Some(mut group) = grouped.remove(&res) else {
            continue;
        };
        // Within each resolution: newest (smallest age) first, then largest size first.
        group.sort_by(|a, b| {
            a.result
                .age
                .cmp(&b.result.age)
                .then_with(|| b.result.size.cmp(&a.result.size))
        });
        groups.push(group);
    }

    let total_cands: usize = groups.iter().map(Vec::len).sum();
    let mut status_keys: Vec<String> = Vec::with_capacity(total_cands * 2);
    for cand in groups.iter().flatten() {
        status_keys.push(crate::http::play::failed_release_key(
            &cand.result.download_url,
        ));
    }
    for cand in groups.iter().flatten() {
        let h = md5_hex(&cand.result.download_url);
        status_keys.push(keys::availability(&h));
    }
    let mut status_vals = state.cache.get_strings(&redis_url, &status_keys).await;
    let avail_vals = status_vals.split_off(total_cands);
    let mut failures = status_vals.into_iter();
    let mut avails = avail_vals.into_iter();

    let max_per_res = crate::availability::max_checks_per_resolution();
    let mut bg_targets: Vec<crate::availability::CheckTarget> = Vec::new();
    let mut rechecks: Vec<crate::availability::CheckTarget> = Vec::new();
    let mut confirmed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut selected: Vec<(Option<&'static str>, RankedCandidate)> =
        Vec::with_capacity(groups.len() * 5);
    for group in groups {
        let mut checked = Vec::with_capacity(group.len());
        for cand in group {
            let failed = failures.next().flatten();
            let avail = avails.next().flatten();
            match listing_decision(failed.as_deref(), avail.as_deref()) {
                Listing::Drop => continue,
                Listing::Show => checked.push((None, avail, cand)),
                Listing::Pending => checked.push((
                    Some("Previously failed to play; rechecking availability\n"),
                    avail,
                    cand,
                )),
            }
        }
        checked.sort_by_key(|(bad, _, _)| bad.is_some());
        let mut scheduled_in_group = 0usize;
        for (bad_label, avail, cand) in checked.into_iter().take(5) {
            let target = || crate::availability::CheckTarget {
                hash: md5_hex(&cand.result.download_url),
                download_url: cand.result.download_url.clone(),
                indexer: cand.result.indexer.clone(),
            };
            if bad_label.is_some() {
                if rechecks.len() < 6 {
                    rechecks.push(target());
                }
            } else if avail.as_deref() == Some(crate::availability::AVAIL_OK) {
                confirmed.insert(md5_hex(&cand.result.download_url));
            } else if avail.is_none()
                && !official_compat
                && scheduled_in_group < max_per_res
                && bg_targets.len() < 6
            {
                bg_targets.push(target());
                scheduled_in_group += 1;
            }
            selected.push((bad_label, cand));
        }
    }
    let mut check_handles = crate::availability::schedule_background_checks(
        state.clone(),
        redis_url.clone(),
        bg_targets,
    );
    check_handles.extend(crate::availability::schedule_rechecks(
        state.clone(),
        redis_url.clone(),
        rechecks,
    ));
    if !official_compat {
        let ranked = selected
            .iter()
            .filter(|(bad, _)| bad.is_none())
            .map(|(_, cand)| {
                (
                    crate::release::detect_resolution(&cand.result.title),
                    crate::availability::CheckTarget {
                        hash: md5_hex(&cand.result.download_url),
                        download_url: cand.result.download_url.clone(),
                        indexer: cand.result.indexer.clone(),
                    },
                )
            })
            .collect();
        crate::availability::schedule_prewarm(
            state.clone(),
            redis_url.clone(),
            ranked,
            check_handles,
        );
    }

    let hashes: Vec<String> = selected
        .iter()
        .map(|(_, cand)| md5_hex(&cand.result.download_url))
        .collect();
    // Duplicate downloads must observe writes made by the preceding stream.
    let unique = {
        let mut seen = std::collections::HashSet::with_capacity(hashes.len());
        hashes.iter().all(|h| seen.insert(h.as_str()))
    };
    let mut prefetched = None;
    if unique {
        let mut lookup = Vec::with_capacity(hashes.len() * 2);
        lookup.extend(hashes.iter().map(|h| keys::token_hash(h)));
        lookup.extend(hashes.iter().map(|h| keys::played(h)));
        let mut values = state.cache.get_strings(&redis_url, &lookup).await;
        let ready_values = values.split_off(hashes.len());
        let tokens = values;
        let pending: Vec<usize> = (0..hashes.len())
            .filter(|&i| ready_values[i].is_none())
            .collect();
        let pending_keys: Vec<String> = pending.iter().map(|&i| keys::stream(&hashes[i])).collect();
        let stored_values = state
            .cache
            .get_json_batch::<ReadyView>(&redis_url, &pending_keys)
            .await;
        let mut ready: Vec<bool> = ready_values.iter().map(Option::is_some).collect();
        for (i, v) in pending.into_iter().zip(stored_values) {
            ready[i] = v.is_some_and(|v| v.0);
        }
        prefetched = Some((tokens.into_iter(), ready.into_iter()));
    }

    let mut streams = Vec::with_capacity(selected.len());
    let mut bad_streams: Vec<bool> = Vec::with_capacity(selected.len());
    let mut writes = Vec::with_capacity(selected.len());
    for ((bad_label, mut cand), hash) in selected.into_iter().zip(hashes) {
        let parsed = parse_release(&cand.result.title, is_series);
        let size_gb = format!("{:.2}", (cand.result.size as f64) / GIGABYTE)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string();
        let card = format_video_card(
            &parsed,
            &CardOptions {
                size_gb: &size_gb,
                source: cand.result.indexer.as_deref().unwrap_or("Usenet"),
                age_days: Some(cand.result.age),
                grabs: cand.result.grabs,
                is_complete: cand.is_complete,
            },
        );

        // Reuse a still-valid opaque token for the same download URL so warm searches
        // do not rewrite tokens. Token still never exposes the indexer URL.
        let token_key = keys::token_hash(&hash);
        let existing = if let Some((tokens, _)) = prefetched.as_mut() {
            tokens.next().flatten()
        } else {
            state.cache.get_string(&redis_url, &token_key).await
        };
        let token = if let Some(existing) = existing {
            existing
        } else {
            let token = generate_opaque_token();
            state
                .cache
                .set_string(
                    &redis_url,
                    &keys::nzb_token(&token),
                    &cand.result.download_url,
                    NZB_TOKEN_TTL_SEC,
                )
                .await;
            state
                .cache
                .set_string(&redis_url, &token_key, &token, NZB_TOKEN_TTL_SEC)
                .await;
            token
        };

        let ready = if let Some((_, ready)) = prefetched.as_mut() {
            ready.next().unwrap_or(false)
        } else {
            state
                .cache
                .get_string(&redis_url, &keys::played(&hash))
                .await
                .is_some()
                || state
                    .cache
                    .get_json::<ReadyView>(&redis_url, &keys::stream(&hash))
                    .await
                    .is_some_and(|v| v.0)
        };
        // Downloading an NZB alone does not prove that the release plays.
        let marker = if bad_label.is_none() && (ready || confirmed.contains(&hash)) {
            "⚡ "
        } else {
            ""
        };
        // Also store stream metadata by MD5 hash for Redis / legacy /nzb/proxy/:hash.nzb parity.
        let file_name = cand
            .result
            .file_name
            .as_ref()
            .unwrap_or(&cand.result.title)
            .clone();
        let stored = StoredStreamMeta {
            download_url: cand.result.download_url,
            title: cand.result.title.clone(),
            size: cand.result.size,
            guid: cand.extracted_guid,
            indexer: cand.result.indexer.unwrap_or_else(|| "Usenet".into()),
            media_type: media_type.clone(),
            file_name,
            raw_imdb_id: decoded.clone(),
            search_key: search_key.clone(),
        };
        let stream_key = keys::stream(&hash);
        if unique {
            writes.push((stream_key, stored));
        } else {
            state
                .cache
                .set_json(&redis_url, &stream_key, &stored, STREAM_TTL_SEC)
                .await;
        }

        let filename = cand
            .result
            .file_name
            .take()
            .filter(|n| !n.is_empty())
            .unwrap_or(cand.result.title);
        let web_ready = addon_base.starts_with("https://")
            && filename
                .len()
                .checked_sub(4)
                .and_then(|i| filename.as_bytes().get(i..))
                .is_some_and(|ext| ext.eq_ignore_ascii_case(b".mp4"))
            && parsed
                .video_codec
                .as_deref()
                .is_some_and(|c| c.contains("264") || c.to_ascii_lowercase().contains("avc"));
        bad_streams.push(bad_label.is_some());
        let card = if let Some(prefix) = bad_label {
            let mut marked = String::with_capacity(card.len() + prefix.len());
            marked.push_str(prefix);
            marked.push_str(&card);
            marked
        } else {
            card
        };
        streams.push(StremioStream {
            name: {
                let icon = resolution_icon(&parsed.resolution);
                let label = resolution_label(&parsed.resolution);
                let mut name = String::with_capacity(icon.len() + marker.len() + label.len() + 1);
                name.push_str(icon);
                name.push(' ');
                name.push_str(marker);
                name.push_str(&label);
                name
            },
            title: card,
            url: (!official_compat).then(|| format!("{}/play/{}", addon_base, token)),
            nzb_url: official_compat.then(|| format!("{}/nzb/{}.nzb", addon_base, token)),
            servers: compat_servers.clone(),
            size: cand.result.size,
            behavior_hints: StreamBehaviorHints {
                binge_group: format!("nzb-{}", resolution_label(&parsed.resolution)),
                not_web_ready: official_compat || !web_ready,
                filename: (!official_compat).then_some(filename),
                video_size: (!official_compat && cand.result.size > 0).then_some(cand.result.size),
            },
        });
    }

    if !writes.is_empty() {
        state
            .cache
            .set_json_batch(&redis_url, &writes, STREAM_TTL_SEC)
            .await;
    }

    let mut ordered: Vec<_> = streams.into_iter().zip(bad_streams).collect();
    ordered.sort_by_key(|(_, bad)| *bad);
    let streams: Vec<_> = ordered.into_iter().map(|(stream, _)| stream).collect();

    crate::http::trace::streams(streams.len());
    Json(StreamResponse { streams }).into_response()
}

#[derive(Debug, PartialEq, Eq)]
enum Listing {
    Show,
    Pending,
    Drop,
}

fn listing_decision(failed: Option<&str>, avail: Option<&str>) -> Listing {
    if avail == Some(crate::availability::AVAIL_MISSING) {
        return Listing::Drop;
    }
    match failed {
        Some(mark) if crate::http::play::is_permanent_mark(mark) => Listing::Drop,
        Some(_) => Listing::Pending,
        None => Listing::Show,
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;

    #[test]
    fn drops_confirmed_failures_and_keeps_uncertain_ones_for_recheck() {
        for mark in [
            "This release is missing Usenet articles. Choose another release.",
            "This release contains corrupted Usenet data. Choose another release.",
            "This release has an unreadable RAR archive. Choose another release.",
            "sample-only",
            "430",
        ] {
            assert_eq!(listing_decision(Some(mark), None), Listing::Drop);
            assert_eq!(listing_decision(Some(mark), Some("ok")), Listing::Drop);
        }
        assert_eq!(listing_decision(None, Some("missing")), Listing::Drop);
        assert_eq!(listing_decision(Some("1"), Some("ok")), Listing::Pending);
        assert_eq!(
            listing_decision(
                Some("This release failed mid-stream (missing Usenet articles). Choose another release."),
                None
            ),
            Listing::Pending
        );
        assert_eq!(listing_decision(None, Some("ok")), Listing::Show);
        assert_eq!(listing_decision(None, None), Listing::Show);
    }
}
