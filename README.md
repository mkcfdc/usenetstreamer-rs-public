# usenetstreamer-rs

[![CI](https://github.com/mkcfdc/usenetstreamer-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/mkcfdc/usenetstreamer-rs/actions/workflows/ci.yml)
[![Docker image](https://github.com/mkcfdc/usenetstreamer-rs/actions/workflows/docker.yml/badge.svg?branch=main)](https://github.com/mkcfdc/usenetstreamer-rs/actions/workflows/docker.yml)
[![License: ISC](https://img.shields.io/badge/license-ISC-blue.svg)](LICENSE)

A single-binary Rust port of the [UsenetStreamer](https://github.com/Sanket9225/UsenetStreamer) Stremio add-on. It searches your Usenet indexers (direct Newznab indexers, Prowlarr or NZBHydra2) and streams NZB releases in Stremio through [stremio-server-rs](https://github.com/mkcfdc/stremio-server-rs), without NZBDav, altMount or `.strm` wrappers.

> **Disclaimer:** This project is unofficial and independent. It is **not affiliated with, endorsed by, or sponsored by Stremio**. "Stremio" is a trademark of its respective owners and is used here only to describe compatibility.

## Attribution and license

Licensed under the **ISC License** (see [LICENSE](LICENSE)). Based on [Sanket9225/UsenetStreamer](https://github.com/Sanket9225/UsenetStreamer) (Deno) and [mkcfdc's fork of it](https://github.com/mkcfdc/UsenetStreamer). The original copyright notice is kept in `LICENSE`.

## Features

- Same Stremio routes, manifest ID (`com.usenet.streamer`), SQLite schema (`nzb_indexers.db`) and Redis key layout as the Deno add-on.
- Direct Newznab indexers, Prowlarr and NZBHydra2.
- **Private mode** (default): no Usenet credentials and no indexer API keys in stream responses.
- Direct HTTP playback through stremio-server-rs, with `redirect` or `proxy` mode, HTTP Range support and automatic session recreation.
- Optional NZBCheck completeness filtering (fail-open).
- Deduplication that keeps resolution variants and alternate copies, device-aware compatibility ranking (4K-first by default, 720p/1080p-first for Roku), HDR10 alternate streams for Dolby Vision releases, Cinemeta and TMDB metadata.
- Search caching, per-indexer backoff on rate limits, and search deadlines.
- Releases that cannot be played return a short fallback video and are moved down the list for 24 hours.
- LAN-only configuration page at `/configure` with install links and masked credentials.
- Optional built-in HTTPS listener (port 7443) using a Stremio-issued or user-supplied certificate.
- CLI indexer management: `usenetstreamer-rs manage list|add|remove|enable|disable`.

## Performance

In a December 2026 side-by-side test against the original Deno add-on with NZBDav, cached searches were about 1.6x faster (and about 12 ms once NZBCheck results are cached), playback started about 2x faster, and idle memory was about 4.6x lower. See [BENCHMARK.md](BENCHMARK.md) for the full numbers and how they were measured.

In the 2027-01-01 mock rerun, warm searches took 31.26 ms median, compared with 3.08 ms in the December mock test and 24.96 ms for an earlier build measured alongside it. A later back-to-back A/B showed that the December image measures about 17.5 ms in the same environment, and that a real regression from `7faf77e` (about 25 ms to about 31 ms) came from re-querying missing status keys on every warm search. Remembering missing keys locally for 5 seconds brings warm searches to about 12 ms.

## Quick start (Docker Compose)

[docker-compose.yml](docker-compose.yml) starts three services: this add-on, [stremio-server-rs](https://github.com/mkcfdc/stremio-server-rs) and Redis 8 (which includes the JSON commands the add-on uses).

```bash
git clone https://github.com/mkcfdc/usenetstreamer-rs.git
cd usenetstreamer-rs
cp .env.example .env
# Edit .env:
#   ADDON_BASE_URL=http://<your-server-lan-ip>:7000
#   ADDON_SHARED_SECRET=$(openssl rand -hex 16)   (paste the generated value)
#   STREMIO_RS_NNTP_HOST / STREMIO_RS_NNTP_USER / STREMIO_RS_NNTP_PASS for your Usenet provider
docker compose up -d
docker compose ps
```

Then open `http://<your-server-lan-ip>:7000/configure` from a device on your LAN, add your indexers, and use the install link on that page (see [Install](#install-in-stremio)).

To run your own build, uncomment `build: .` in the compose file and run `docker compose up -d --build`.

### Usenet provider setup (on the streaming server)

In private mode the add-on never sends Usenet credentials. The streaming server logs in to your provider with credentials stored on the server itself. Configure them in one of two ways:

1. Environment variables on the `stremio` service (set them in `.env`): `STREMIO_RS_NNTP_HOST`, `STREMIO_RS_NNTP_PORT` (default `563`), `STREMIO_RS_NNTP_TLS` (default `1`), `STREMIO_RS_NNTP_USER`, `STREMIO_RS_NNTP_PASS`, `STREMIO_RS_NNTP_CONNECTIONS` (default `8`).
2. A JSON file `nntp_servers.json` in the server's data directory (`/root/.stremio-server/stremio-rs/` in the container, inside the `stremio_data` volume), readable only by its owner (`chmod 600`):

```json
[
  { "host": "news.example-provider.com", "port": 563, "tls": true, "user": "your-username", "pass": "your-password", "connections": 8 }
]
```

To configure several Usenet providers, list them in this JSON file in failover order.

Restart the `stremio` service after changing provider settings. See the [stremio-server-rs README](https://github.com/mkcfdc/stremio-server-rs#environment-variables) for details.

## Install in Stremio

1. Open `http://<add-on-host>:7000/configure` from your LAN. The page is only served to LAN, loopback, link-local and Tailscale clients.
2. Set `ADDON_BASE_URL` (for example `http://192.168.1.10:7000`) and `ADDON_SHARED_SECRET` if they are not set by environment variables.
3. Choose the indexing method and add your indexers (or Prowlarr / NZBHydra2 URL and API key). Use **Test** to check an indexer.
4. Click **Install in Stremio**, or **Copy link** and paste the manifest URL (`http://<add-on-host>:7000/<secret>/manifest.json`) into Stremio's add-on search box.

The install link contains your shared secret. Anyone who has it can search your indexers through the add-on, so do not share it.

Until `ADDON_BASE_URL` and `ADDON_SHARED_SECRET` are configured, manifest and stream requests return `503` with a "Configuration required" message.

## Private mode (default)

With `OFFICIAL_SERVER_COMPAT=false` (the default):

- Stream responses contain **no Usenet credentials**: the Stremio `servers` field is omitted.
- Stream responses contain **no indexer API keys or indexer URLs**: each stream is a URL `/play/<opaque token>` on this add-on. The add-on fetches the NZB server-side and creates a playback session on stremio-server-rs, which uses its own server-side NNTP configuration.

## Playback modes

Private-mode streams play through `/play/<token>` on the add-on. `PLAYBACK_MODE` decides how the video reaches the player:

| Mode | Behaviour |
|---|---|
| `proxy` | The add-on forwards the video bytes and HTTP Range requests from stremio-server-rs to the player. Works on any network. The video traffic passes through the add-on host. |
| `redirect` (built-in default) | The add-on checks that the release can be read, then answers with a `302` redirect to `STREMIO_SERVER_PUBLIC_URL`, so the player streams directly from the streaming server. If `STREMIO_SERVER_PUBLIC_URL` is empty, the add-on proxies instead. |

The Compose file sets `PLAYBACK_MODE=proxy`. Use `proxy` if your router has **DNS rebinding protection**: such routers refuse DNS answers for `*.stremio.rocks` names (the HTTPS hostnames Stremio issues for private IP addresses) when they point to private IPs, so players cannot reach the streaming server's `https://<ip-with-dashes>.<id>.stremio.rocks:12470` address and redirect mode fails. `redirect` is useful when players can reach that address and you want video traffic to bypass the add-on.

`STREMIO_SERVER_URL` is the address the add-on uses to reach stremio-server-rs (in Compose, `http://stremio:11470`).

## Official Stremio server compatibility mode (experimental, unverified)

`OFFICIAL_SERVER_COMPAT=true` makes stream responses include standard Stremio `servers` entries (`nntps://user:pass@host:port/connections`) and an `nzbUrl`, so the official Stremio streaming server (v4.23+) can play NZB streams. The NNTP servers for this mode are entered on the `/configure` page.

- **Experimental and unverified:** this mode has not been verified against the official Stremio server in this release.
- **Security warning:** it puts your Usenet login in stream responses, visible to anyone who can request streams from the add-on. Use it only on a trusted LAN.

## Configuration

Settings come from environment variables first, then from the SQLite database (editable on `/configure`), then from the built-in default. A setting fixed by an environment variable cannot be changed on the configuration page.

| Variable | Default | Description |
|---|---|---|
| `PORT` | `7000` | HTTP port |
| `DB_PATH` | `nzb_indexers.db` (`/data/nzb_indexers.db` in Docker) | SQLite database path. `indexer-backoff.json` and `httpsCert.json` are stored beside it |
| `ADDON_BASE_URL` | *(required)* | URL players use to reach this add-on, e.g. `http://192.168.1.10:7000` |
| `ADDON_SHARED_SECRET` | *(required)* | Secret path segment of the manifest and stream URLs |
| `REDIS_URL` | `redis://redis:6379` | Redis connection string. Without Redis the add-on uses an in-memory cache |
| `INDEXING_METHOD` | `direct` | `direct`, `prowlarr` or `nzbhydra2` (informational; Prowlarr/NZBHydra2 are used when their URL and key are set) |
| `PROWLARR_URL`, `PROWLARR_API_KEY` | *(empty)* | Prowlarr instance |
| `NZBHYDRA_URL`, `NZBHYDRA_API_KEY` | *(empty)* | NZBHydra2 instance |
| `NZB_CHECK_URL` | `https://checknzb.filmwhisper.dev` | NZBCheck completeness service |
| `NZB_CHECK_API_KEY` | *(empty, disabled)* | NZBCheck API key. NZBCheck is used only when a real key is set |
| `STREMIO_SERVER_URL` | `http://127.0.0.1:11470` | stremio-server-rs address used by the add-on |
| `STREMIO_SERVER_PUBLIC_URL` | *(empty)* | stremio-server-rs address reachable by players, used by `redirect` mode |
| `HDR10_SERVER_URL` | deployment-specific built-in address (set explicitly for your server) | Streaming server address reachable by players, used for HDR10 alternate streams. Set to `off` to disable these entries. |
| `PLAYBACK_MODE` | `redirect` (`proxy` in the Compose file) | `redirect` or `proxy` |
| `OFFICIAL_SERVER_COMPAT` | `false` | `true` enables the experimental official-server compatibility mode |
| `HIDE_DISC_RELEASES` | `false` | `true` hides full-disc releases (ISO, IMG, BIN, BDMV, VIDEO_TS, DVD5/DVD9, COMPLETE.BLURAY, BR-DISK). When `false`, disc releases are shown labeled `Disc image` and ranked below normal releases (DVD lowest). |
| `ADDON_ID` | `com.usenet.streamer` | Manifest ID, e.g. to run a second instance side by side |
| `ADDON_NAME` | `UsenetStreamer` | Manifest name |
| `TMDB_API_KEY` | *(empty)* | Optional TMDB key for metadata when Cinemeta has no match |
| `CINEMETA_URL` | `https://v3-cinemeta.strem.io/meta` | Cinemeta metadata endpoint |
| `TMDB_API_BASE` | `https://api.themoviedb.org/3` | TMDB API base |
| `HTTPS_PORT` | `7443` | Built-in HTTPS port |
| `HTTPS_DISABLED` | `false` | `true` disables the HTTPS listener |
| `HTTPS_IP` | *(automatic)* | IPv4 address for the Stremio-issued certificate |
| `HTTPS_TLS_CERT`, `HTTPS_TLS_KEY` | *(empty)* | PEM certificate and key to use instead of the Stremio certificate |
| `HTTPS_TLS_HOSTNAME` | *(from certificate)* | Hostname of the user-supplied certificate |
| `RUST_LOG` | `info` | Log level |

The automatically requested HTTPS certificate is cached in `httpsCert.json` (mode 0600) beside the database and renewed 14 days before expiry.

### Reverse proxy

When a reverse proxy on your LAN forwards the original `Host` and `X-Forwarded-Proto: https`, manifest logos, install links and playback URLs use that HTTPS origin. Forwarded headers are only trusted from LAN peers. Direct HTTP requests keep working as usual.

## Search caching and indexer rate limits

- Complete searches, including genuinely empty ones, are cached for 24 hours (`search:<id>` and `search:<id>:<season>:<episode>`).
- If any indexer fails, the combined search is not cached. Successful responses from individual direct Newznab indexers are reused for up to 24 hours, so retrying does not query those indexers again.
- HTTP 429 and Newznab request-limit errors pause only the affected indexer. The pause honors `Retry-After`; otherwise it starts at 15 minutes and doubles on repeated limits, up to 6 hours. Backoff state is saved beside the database in `indexer-backoff.json` (mode 0600).
- Direct indexers run in parallel. The add-on returns available results after 4 seconds if another indexer is still pending, and stops waiting after at most 6 seconds. Optional NZBCheck is limited to 1 second, and a stream request returns within 8 seconds.
- Optional NZBCheck results are cached when Redis is available: 6 hours for complete releases, 30 minutes for incomplete releases and 2 hours for unknown releases. Entries within 10 minutes of expiry are refreshed in the background.
- Each stream request logs a redacted route, a hashed media ID, total duration, cache source, and per-indexer status, duration and result count.

## Docker image

`ghcr.io/mkcfdc/usenetstreamer-rs` (linux/amd64 and linux/arm64), built from the [Dockerfile](Dockerfile) on Alpine with a static musl binary, running as an unprivileged user with data in `/data`.

## Building from source

Requires current stable Rust (1.89 or newer for the locked dependencies).

```bash
cargo build --release --locked
DB_PATH=./nzb_indexers.db ADDON_BASE_URL=http://127.0.0.1:7000 ./target/release/usenetstreamer-rs
```

Static Linux binary (musl):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
```

## Security notes

- The `/configure` page and the `/api/*` admin endpoints have **no authentication**. They only accept clients from private, loopback, link-local and Tailscale (100.64.0.0/10) addresses, and stored credentials are masked in API responses. Keep them on your LAN: **do not expose the add-on to the internet** through port forwarding or a public reverse proxy. Docker's port publishing can make outside clients appear to come from the Docker bridge, so bind the published ports to your LAN address (`ADDON_BIND_IP`) if the host is reachable from outside.
- The install URL contains `ADDON_SHARED_SECRET`. Treat it like a password.
- Keep `OFFICIAL_SERVER_COMPAT` off unless you understand that it exposes your Usenet login in stream responses.
- Store Usenet provider credentials only on the streaming server, in environment variables or a mode-0600 `nntp_servers.json`.
- Redis is not published to the host by the Compose file.

See [SECURITY.md](SECURITY.md) for reporting vulnerabilities.

## Stream list

- **⚡** in the stream name means the release was confirmed available by `POST /nzb/check` or has previously played successfully through the add-on. Unchecked releases have no ⚡.
- Releases confirmed unavailable on all providers, or that failed permanently (missing articles, corrupted data, unreadable or unsupported archives, sample only), are omitted from the list for 24 hours.
- A release interrupted for a transient or unknown reason is shown last while it is rechecked in the background. It returns to normal if the check succeeds and is hidden if articles are missing. Closing the player or seeking never marks a release as failed.

### Duplicates and ranking

- Releases are deduplicated by their full normalized title, ignoring case, punctuation and file extensions. Different resolutions and dynamic ranges remain separate entries. Each entry keeps up to three alternate copies, preferring different indexers. If the primary copy is confirmed unavailable, a viable alternate is listed instead.
- By default, releases are grouped by resolution: 4K, 2K, 1080p, 720p, then unknown.
- Within a resolution, SDR and HDR releases without Dolby Vision rank first, followed by Dolby Vision with an HDR fallback, then Dolby Vision only. Confirmed available releases (⚡) get a bonus, and CAM/telesync releases are ranked lower. Releases with an unresolved transient failure go last.
- **Roku profile** (header `X-Device-Profile: roku` or `X-Stremio-Device: roku`, query `device=roku` or `profile=roku`, or a `roku-stremio` user agent): 720p comes first, then 1080p, then SD and unknown. It prefers 8-bit H.264 and AAC/AC3/EAC3 audio, and ranks 10-bit H.264, AV1/VP9 and releases with only DTS/TrueHD audio lower.

### Auto-play next episode (`behaviorHints.bingeGroup`)

Official Stremio apps auto-play the next episode from a stream with exactly the same `behaviorHints.bingeGroup`. The group is case-sensitive and has the stable format `nzb-{resolution}-{dynamic range}`. It is the same for every device profile.

- **Resolution**: `4K` (2160p), `1080p`, `720p`, `576p`, `540p`, `480p`, `360p`, or `Unknown`.
- **Dynamic range**, parsed from the release title:
  - `DV`: Dolby Vision only.
  - `DV-HDR10`: Dolby Vision with an HDR fallback.
  - `HDR10`: HDR without Dolby Vision, including HDR, HDR10, HDR10+ and HLG.
  - `SDR`: no HDR or Dolby Vision marker in the release title.

Examples: `nzb-4K-DV`, `nzb-4K-DV-HDR10`, `nzb-4K-HDR10`, `nzb-4K-SDR`, `nzb-1080p-SDR`. Previously the group contained only the resolution (for example `nzb-2160P`).

The stream details are returned in the canonical `description` field (previously the legacy `title` field), with unchanged content.

### HDR10 alternate streams

For each Dolby Vision release, the default device profile also returns an **HDR10 (DV removed)** entry directly after the original. It plays HLS from the streaming server, which copies the video and removes Dolby Vision metadata. The entry inherits the original release's **⚡** badge and uses the binge group `nzb-{resolution}-HDR10`, so auto-play continues with HDR10.

No alternate entry is returned for the Roku profile, which handles playback itself, or when the release or filename identifies Dolby Vision profile 5. Profile 5 has no HDR10 base layer. If an unknown profile turns out to be profile 5, the streaming server refuses playback with HTTP 422; choose the original stream instead.

The HLS URL embeds the full add-on `/play/<token>` URL. This is the same short-lived opaque token as the original stream and does not contain indexer or add-on API keys. The streaming server must be able to reach the add-on address, and players must be on a network that can reach `HDR10_SERVER_URL`. The HDR10 entry opens on the default audio track. A current stremio-server-rs supports selecting audio with `audioTrack=N` and exposing embedded text subtitles through `/subtitlesTracks` and `/embedded/N.vtt`. External subtitles also work.

## Background availability checks and API budget

- Background checks omit `sample` by default and use the streaming server's default (20 segments). Set `AVAIL_CHECK_SAMPLES` to override it.
- `PREWARM_ENABLED` (default `true`): after availability checks finish, asks the streaming server to prewarm the highest-ranked release verified as available. Only already cached NZBs are used. Set `PREWARM_PER_RESOLUTION=true` to prewarm the best verified release in each resolution instead.
- `BACKGROUND_NZB_DAILY_LIMIT` (default `50`): maximum background NZB downloads per indexer per UTC day, resetting at 00:00 UTC. `0` disables background downloads.
- `BACKGROUND_NZB_DAILY_LIMITS` (default empty): per-indexer overrides, for example `NZBGeek=50,NZBPlanet=20`, or a JSON object.
- `BACKGROUND_INDEXER_LIMIT_PERCENT` (default `80`): stop background downloads when the indexer's reported API or grab usage reaches this percentage. Limits are read passively from indexer search responses, NZB download responses, headers, and configuration tests; no extra indexer requests are made for this.
- Background downloads also skip indexers in backoff. Cached NZBs and concurrent downloads of the same NZB are reused. Counts are stored in the SQLite database and survive restarts.
- User-initiated NZB downloads do not consume the background budget. Existing indexer backoff still applies to all downloads.
- `INDEXER_API_DAILY_LIMITS` (default empty): optional per-indexer limit on API searches, for example `NZBGeek=100,NZBPlanet=50`. The window follows the indexer's reported reset time, or is a rolling 24 hours if that is unknown.
- `INDEXER_API_USER_RESERVE` (default `5`): number of API searches per indexer kept exclusively for user-initiated requests. Background searches cannot use this reserve.
- `/api/health` includes counts and remaining budgets under `backgroundNzbBudget`, without API keys. Each background download is also logged with its remaining budget.

## Limitations

- Stored (uncompressed) RAR, 7z and ZIP archives and plain video files are streamed directly by stremio-server-rs. Compressed archives must be downloaded and extracted before playback, which delays the start. Encrypted or incomplete archives may return the fallback video.
- If a release is missing articles on your Usenet provider (for example because they were removed), playback returns the fallback video and the release is hidden from the list for 24 hours. Only another provider that still has the articles can play it.
- NZBCheck completeness filtering depends on an external service.
- Search depends on your indexers' API limits.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [CHANGELOG.md](CHANGELOG.md).

### Reliability & Caching Environment Variables

| Variable | Default | Description |
| --- | --- | --- |
| `AVAIL_CHECK_ENABLED` | `true` | Enable background Usenet article availability probes via `stremio-server-rs` `POST /nzb/check` |
| `AVAIL_CHECK_MAX_PER_RES` | `2` | Max uncached releases per resolution probed in the background per search (clamped `0..=5`, max 6 per search) |
| `AVAIL_CHECK_TIMEOUT_MS` | `6000` | Per-release NNTP `STAT` probe deadline in milliseconds (clamped `500..=15000`) |
| `NZB_CACHE_MAX_BYTES` | `4194304` | Max size in bytes for caching downloaded NZB bodies in Redis / L1 cache (default 4 MiB, 6 h TTL) |
