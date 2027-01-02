//! Build and return Stremio streams for selected releases.

use crate::cache::{generate_opaque_token, keys, md5_hex, NZB_TOKEN_TTL_SEC, STREAM_TTL_SEC};
use crate::config::SearchProvider;
use crate::http::check_maintenance;
use crate::indexer::{AlternateCopy, SearchResult};
use crate::nzbcheck::{check_nzb_batch, NzbCheckItem};
use crate::release::{
    binge_group, detect_device_profile, extract_guid_from_url, format_video_card, parse_release,
    parse_requested_id, resolution_icon, resolution_label, resolution_rank_for_profile,
    score_release, CardOptions, ScoreInput,
};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::*;

fn apply_alternate(base: &SearchResult, alt: &AlternateCopy) -> SearchResult {
    SearchResult {
        guid: alt.guid.clone(),
        title: base.title.clone(),
        download_url: alt.download_url.clone(),
        size: alt.size,
        file_name: alt.file_name.clone().or_else(|| base.file_name.clone()),
        indexer: alt.indexer.clone().or_else(|| base.indexer.clone()),
        age: alt.age,
        grabs: alt.grabs,
        protocol: base.protocol.clone(),
        alternates: Vec::new(),
    }
}

use super::hdr10::extra_stream_variants;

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

    let profile = detect_device_profile(uri.query(), &headers);

    let Some((results, redis_url, search_key)) =
        find_releases(&state, &media_type, &req_info).await
    else {
        return Json(json!({ "streams": [] })).into_response();
    };

    let is_hydra = state.cfg.search_provider() == SearchProvider::Hydra;
    let mut check_items = Vec::with_capacity(results.len());
    let mut valid: Vec<(SearchResult, String)> = Vec::with_capacity(results.len());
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
        for alt in &r.alternates {
            if let (Some(ref a_idx), Some(ref a_guid)) = (&alt.indexer, &alt.guid) {
                if !a_idx.is_empty() && !a_guid.is_empty() {
                    check_items.push(NzbCheckItem {
                        source_indexer: a_idx.clone(),
                        file_id: extract_guid_from_url(a_guid, is_hydra),
                    });
                }
            }
        }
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

    // Collect every unique download URL (primaries + alternates) so we can prefetch
    // failure, availability, and played/readiness status in one pipelined batch before ranking.
    let mut all_urls: Vec<String> = Vec::with_capacity(valid.len());
    let mut url_index: HashMap<String, usize> = HashMap::with_capacity(valid.len());
    for (r, _) in &valid {
        if !url_index.contains_key(&r.download_url) {
            url_index.insert(r.download_url.clone(), all_urls.len());
            all_urls.push(r.download_url.clone());
        }
        for alt in &r.alternates {
            if !alt.download_url.is_empty() && !url_index.contains_key(&alt.download_url) {
                url_index.insert(alt.download_url.clone(), all_urls.len());
                all_urls.push(alt.download_url.clone());
            }
        }
    }
    let all_hashes: Vec<String> = all_urls.iter().map(|u| md5_hex(u)).collect();
    let n_urls = all_urls.len();

    let mut status_keys: Vec<String> = Vec::with_capacity(n_urls * 3);
    for u in &all_urls {
        status_keys.push(crate::http::play::failed_release_key(u));
    }
    for h in &all_hashes {
        status_keys.push(keys::availability(h));
    }
    for h in &all_hashes {
        status_keys.push(keys::played(h));
    }
    let mut status_vals = state.cache.get_strings(&redis_url, &status_keys).await;
    let played_vals = status_vals.split_off(n_urls * 2);
    let avail_vals = status_vals.split_off(n_urls);
    let failed_vals = status_vals;

    // Also check legacy ReadyView for URLs that don't have a played key yet.
    let pending_ready_idx: Vec<usize> = (0..n_urls).filter(|&i| played_vals[i].is_none()).collect();
    let pending_ready_keys: Vec<String> = pending_ready_idx
        .iter()
        .map(|&i| keys::stream(&all_hashes[i]))
        .collect();
    let stored_ready_vals = state
        .cache
        .get_json_batch::<ReadyView>(&redis_url, &pending_ready_keys)
        .await;
    let mut ready_flags: Vec<bool> = played_vals.iter().map(Option::is_some).collect();
    for (i, v) in pending_ready_idx.into_iter().zip(stored_ready_vals) {
        if v.is_some_and(|v| v.0) {
            ready_flags[i] = true;
        }
    }

    let is_series = media_type == "series";
    let hide_disc = state.cfg.hide_disc_releases();
    let mut grouped: HashMap<&'static str, Vec<RankedCandidate>> = HashMap::new();

    for (r, guid) in valid {
        let eval_copy = |dl_url: &str, idx_name: &str, g: &str| {
            let ck = format!("{}:{}", idx_name.to_ascii_lowercase(), g);
            let status = nzb_data.get(&ck);
            let is_complete = status.and_then(|s| s.is_complete);
            if is_complete == Some(false) {
                return (Listing::Drop, None, false, is_complete);
            }
            let pos = url_index.get(dl_url).copied();
            let failed = pos.and_then(|i| failed_vals[i].as_deref());
            let avail = pos.and_then(|i| avail_vals[i].clone());
            let ready = pos.is_some_and(|i| ready_flags[i]);
            let decision = listing_decision(failed, avail.as_deref());
            (decision, avail, ready, is_complete)
        };

        let idx_name = r.indexer.as_deref().unwrap_or("Usenet");
        let (mut decision, mut avail, mut ready, mut is_complete) =
            eval_copy(&r.download_url, idx_name, &guid);
        let mut chosen_result = r;
        let mut chosen_guid = guid;

        // If the primary copy is confirmed dead/dropped, promote the first viable alternate
        // copy from another indexer without performing any extra search or download.
        if decision == Listing::Drop && !chosen_result.alternates.is_empty() {
            for alt in &chosen_result.alternates {
                let Some(ref a_guid_raw) = alt.guid else {
                    continue;
                };
                if a_guid_raw.is_empty() || alt.download_url.is_empty() {
                    continue;
                }
                let a_idx = alt
                    .indexer
                    .as_deref()
                    .or(chosen_result.indexer.as_deref())
                    .unwrap_or("Usenet");
                let a_guid = extract_guid_from_url(a_guid_raw, is_hydra);
                let (a_dec, a_avail, a_ready, a_comp) =
                    eval_copy(&alt.download_url, a_idx, &a_guid);
                if a_dec != Listing::Drop {
                    chosen_result = apply_alternate(&chosen_result, alt);
                    chosen_guid = a_guid;
                    decision = a_dec;
                    avail = a_avail;
                    ready = a_ready;
                    is_complete = a_comp;
                    break;
                }
            }
        }

        if decision == Listing::Drop {
            continue;
        }

        let bad_label = match decision {
            Listing::Pending => Some("Previously failed to play; rechecking availability\n"),
            Listing::Show => None,
            Listing::Drop => continue,
        };

        // Parse once before selection so compatibility scoring, checks, and prewarm share it.
        let detected = crate::release::detect_resolution(&chosen_result.title);
        let parsed = parse_release(&chosen_result.title, is_series);
        if hide_disc && parsed.is_disc() {
            continue;
        }
        let verified = bad_label.is_none()
            && (ready || avail.as_deref() == Some(crate::availability::AVAIL_OK));
        let score = score_release(
            profile,
            &ScoreInput {
                parsed: &parsed,
                verified,
                pending_failure: bad_label.is_some(),
            },
        );

        let candidate = RankedCandidate {
            result: chosen_result,
            parsed,
            extracted_guid: chosen_guid,
            is_complete,
            bad_label,
            avail,
            ready,
            score,
        };
        grouped.entry(detected).or_default().push(candidate);
    }

    // Order resolution groups per device profile (4K-first for Default, 720p/1080p-first for Roku).
    let mut sorted_resolutions: Vec<&'static str> = grouped.keys().copied().collect();
    sorted_resolutions.sort_by(|a, b| {
        resolution_rank_for_profile(profile, b)
            .cmp(&resolution_rank_for_profile(profile, a))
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

    let max_per_res = crate::availability::max_checks_per_resolution();
    let mut bg_targets: Vec<crate::availability::CheckTarget> = Vec::new();
    let mut rechecks: Vec<crate::availability::CheckTarget> = Vec::new();
    let mut confirmed: HashSet<String> = HashSet::new();
    let mut selected: Vec<RankedCandidate> = Vec::with_capacity(sorted_resolutions.len() * 5);

    for res in sorted_resolutions {
        let Some(mut group) = grouped.remove(&res) else {
            continue;
        };
        // Within each resolution: highest compatibility score first, then newest (smallest age), then largest size.
        group.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.result.age.cmp(&b.result.age))
                .then_with(|| b.result.size.cmp(&a.result.size))
        });

        let mut scheduled_in_group = 0usize;
        for cand in group.into_iter().take(5) {
            let hash = md5_hex(&cand.result.download_url);
            let target = || crate::availability::CheckTarget {
                hash: hash.clone(),
                download_url: cand.result.download_url.clone(),
                indexer: cand.result.indexer.clone(),
            };
            if cand.bad_label.is_some() {
                if rechecks.len() < 6 {
                    rechecks.push(target());
                }
            } else if cand.avail.as_deref() == Some(crate::availability::AVAIL_OK) {
                confirmed.insert(hash);
            } else if cand.avail.is_none()
                && !official_compat
                && scheduled_in_group < max_per_res
                && bg_targets.len() < 6
            {
                bg_targets.push(target());
                scheduled_in_group += 1;
            }
            selected.push(cand);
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
            .filter(|cand| cand.bad_label.is_none())
            .map(|cand| {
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
        .map(|cand| md5_hex(&cand.result.download_url))
        .collect();
    // Duplicate downloads must observe writes made by the preceding stream.
    let unique = {
        let mut seen = HashSet::with_capacity(hashes.len());
        hashes.iter().all(|h| seen.insert(h.as_str()))
    };
    let mut prefetched_tokens = if unique {
        let lookup: Vec<String> = hashes.iter().map(|h| keys::token_hash(h)).collect();
        Some(
            state
                .cache
                .get_strings(&redis_url, &lookup)
                .await
                .into_iter(),
        )
    } else {
        None
    };

    let hdr10_server = super::hdr10::server_url(&state);
    let mut streams = Vec::with_capacity(selected.len());
    let mut bad_streams: Vec<bool> = Vec::with_capacity(selected.len());
    let mut writes = Vec::with_capacity(selected.len());

    for (mut cand, hash) in selected.into_iter().zip(hashes) {
        let size_gb = format!("{:.2}", (cand.result.size as f64) / GIGABYTE)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string();
        let card = format_video_card(
            &cand.parsed,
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
        let existing = if let Some(tokens) = prefetched_tokens.as_mut() {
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

        // Downloading an NZB alone does not prove that the release plays.
        let marker = if cand.bad_label.is_none() && (cand.ready || confirmed.contains(&hash)) {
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
            && cand
                .parsed
                .video_codec
                .as_deref()
                .is_some_and(|c| c.contains("264") || c.to_ascii_lowercase().contains("avc"));
        let is_bad = cand.bad_label.is_some();
        let card = if let Some(prefix) = cand.bad_label {
            let mut marked = String::with_capacity(card.len() + prefix.len());
            marked.push_str(prefix);
            marked.push_str(&card);
            marked
        } else {
            card
        };

        let primary_stream = StremioStream {
            name: {
                let icon = resolution_icon(&cand.parsed.resolution);
                let label = resolution_label(&cand.parsed.resolution);
                let disc_tag = if cand.parsed.is_disc() {
                    " · Disc image"
                } else {
                    ""
                };
                let mut name = String::with_capacity(
                    icon.len() + marker.len() + label.len() + disc_tag.len() + 1,
                );
                name.push_str(icon);
                name.push(' ');
                name.push_str(marker);
                name.push_str(&label);
                name.push_str(disc_tag);
                name
            },
            description: card,
            url: (!official_compat).then(|| format!("{}/play/{}", addon_base, token)),
            nzb_url: official_compat.then(|| format!("{}/nzb/{}.nzb", addon_base, token)),
            servers: compat_servers.clone(),
            size: cand.result.size,
            behavior_hints: StreamBehaviorHints {
                binge_group: binge_group(&cand.parsed),
                not_web_ready: official_compat || !web_ready,
                filename: (!official_compat).then_some(filename),
                video_size: (!official_compat && cand.result.size > 0).then_some(cand.result.size),
            },
        };

        let extras = extra_stream_variants(
            &cand.parsed,
            &primary_stream,
            &token,
            &addon_base,
            profile,
            hdr10_server.as_deref(),
        );
        streams.push(primary_stream);
        bad_streams.push(is_bad);
        for extra in extras {
            streams.push(extra);
            bad_streams.push(is_bad);
        }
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
