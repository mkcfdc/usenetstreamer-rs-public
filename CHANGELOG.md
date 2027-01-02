# Changelog

All notable changes to `usenetstreamer-rs` are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## 2027-01-01

### Added
- Disc-image release detection (ISO, IMG, BIN, BDMV, COMPLETE.BLURAY, BR-DISK, BD25/50/66/100, VIDEO_TS, DVD5/DVD9, DVDR): disc releases are labeled `Disc image` in the stream title and card, ranked below normal releases (with DVD discs lowest since they require transcoding), and can be hidden with `HIDE_DISC_RELEASES=true` (default `false`).
- HDR10 alternate streams for Dolby Vision releases: the default device profile adds an **HDR10 (DV removed)** entry next to each original, except for Dolby Vision profile 5 and the Roku profile. Configured with `HDR10_SERVER_URL` (`off` disables it).
- Compatibility ranking and a Roku device profile. Releases without Dolby Vision rank first, confirmed ⚡ releases get a bonus, and CAM releases are ranked lower.
- Indexer API search limits with `INDEXER_API_DAILY_LIMITS` and `INDEXER_API_USER_RESERVE`.
- Prewarming of the best verified release and a persistent per-indexer daily budget for background NZB downloads.
- Reliability improvements: XML fallback for indexer responses, partial search caching, NZB caching with HTTP 429 backoff, background availability checks and mid-stream failure tracking.

### Changed
- Warm searches remember Redis keys that were recently missing for 5 seconds, so absent status keys are not re-queried on every request. Local writes and deletes clear the entry immediately.
- Added the January 1 mock benchmark rerun to the documentation, including the slower cached-search results.
- `behaviorHints.bingeGroup` now includes the dynamic range (`nzb-{resolution}-{dynamic range}`), and stream details are returned in the canonical `description` field.
- The ⚡ badge now appears only for releases confirmed available or previously played successfully. Releases confirmed unavailable or permanently failed are hidden; transient or unknown failures trigger a new availability check.

### Fixed
- Deduplication no longer merges different resolution variants and keeps up to three alternate copies of each release.

## Initial release and earlier changes

### Added
- Initial public release of the Rust port of UsenetStreamer: private-mode NZB streaming through stremio-server-rs, direct Newznab, Prowlarr and NZBHydra2 search, optional NZBCheck filtering, LAN-only configuration page with install links, optional HTTPS listener and reverse-proxy support.
- Direct HTTP playback (`/play/<token>`) with `redirect` and `proxy` modes, Range support, automatic session recreation, and a fallback video for releases that cannot be played.
- Search caching, per-indexer rate-limit backoff, search deadlines and redacted request tracing.
- Docker Compose stack with stremio-server-rs and Redis, CI, and a multi-arch GHCR image workflow.

- NZBCheck results, including unknown releases, are cached in Redis and refreshed in the background shortly before expiry.

### Changed
- The default `STREMIO_SERVER_URL` is now `http://127.0.0.1:11470` instead of a deployment-specific address.
- Documentation and defaults no longer refer to any specific installation.
