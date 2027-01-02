# Benchmarks: UsenetStreamer (Deno + NZBDav) vs `usenetstreamer-rs` + `stremio-server-rs`

These numbers come from one real home deployment, measured in December 2026. Both versions ran side by side on the same Linux VM, with the same indexers, Redis cache and Usenet provider. They show what to expect, not guaranteed results: indexer response times, provider speed and your network matter more than anything else.

- **Deno:** the original [UsenetStreamer](https://github.com/Sanket9225/UsenetStreamer) add-on, with playback through NZBDav (WebDAV).
- **Rust:** `usenetstreamer-rs`, with playback through [`stremio-server-rs`](https://github.com/mkcfdc/stremio-server-rs) streaming NZBs directly over NNTP (no NZBDav).

Cached searches use titles that were already in Redis, so no live indexer searches were run for those rows.

---

## Deno vs Rust

| Category | Metric | Deno + NZBDav | Rust | Delta |
|---|---|---:|---:|---|
| **Footprint** | Idle memory | 213 MB | **46 MB** | **~4.6x less** |
| | Install size | 653 MB | **21 MB** | **~31x smaller** |
| **Search (cached)** | Movie, warm | 272 ms | **170 ms** | 1.6x faster |
| | Series episode, warm | 253 ms | **150 ms** | 1.7x faster |
| | CPU per warm search | 60–70 ms | **~10 ms** | ~6x less |
| **Search (cold)** | Movie | 2,336 ms | **2,087 ms** | Limited by indexers |
| | Series episode | 1,319 ms | **1,172 ms** | Limited by indexers |
| **Results** | Streams returned (movie / series) | 18 / 25 | **18 / 25** | Identical |
| **Playback** | Time to first byte | 5.8 s | **2.6 s** | 2.2x faster |
| | Seek | 686 ms | **346 ms** | 2.0x faster |
| | Warm (cached) read | 261 ms | **8 ms** | ~33x faster |

Search timings include the external NZBCheck availability lookup, which was later cached (see below).

---

## Later optimizations (Rust only)

### NZBCheck caching

NZBCheck results, including "unknown" answers, are now cached in Redis and refreshed in the background.

| Metric | Before | After |
|---|---:|---:|
| Cached movie search, median | 196.5 ms | **11.5 ms** |
| NZBCheck step | ~191 ms | **~1 ms** |

Returned stream lists were identical before and after.

### Code split and hot-path work

Mock benchmark: mock Redis, 50 mock releases, no network.

| Metric | Before | After |
|---|---:|---:|
| Warm search median | 7.22 ms | **3.08 ms** |
| Warm search p95 | 11.64 ms | **4.10 ms** |
| CPU per warm search | 3.61 ms | **2.08 ms** |
| First search after startup | 26.75 ms | **18.68 ms** |
| Idle RSS | 6.7 MB | 6.7 MB |

### Streaming server: NNTP connections and read-ahead

`stremio-server-rs` with 8 → 24 provider connections and 4 → 16 segments of read-ahead (24 MiB cap), on a 2160p release:

| Metric | Before | After |
|---|---:|---:|
| Sustained throughput | 12–16 MiB/s | **19–25 MiB/s** |

Time to first byte and seek varied too much between runs to show a clear change.

### Example 4K playback

A 74 GB 2160p remux streamed directly over NNTP:

| Metric | Result |
|---|---:|
| First bytes | 0.72 s |
| Seek | 1.26 s |
| First HLS segment | 3.9 s |

---

## Rerun on 2027-01-01

Mock benchmark on the same 6-vCPU VM after enabling AVX2: mock Redis and 50 mock releases, with no indexer searches and no Usenet provider fetches. The current image is `b948225`. An earlier image from the same morning (`08f5847`) ran in the same isolated container for comparison.

| Metric | Previously recorded | Current (b948225) | Change | Earlier build rerun (08f5847) |
|---|---:|---:|---:|---:|
| Warm search median | 3.08 ms | 31.26 ms | +915.0% | 24.96 ms |
| Warm search p95 | 4.10 ms | 47.58 ms | +1060.6% | 37.89 ms |
| CPU per warm search | 2.08 ms | 19.90 ms | +856.7% | 15.25 ms |
| First search after startup | 18.68 ms | 176.13 ms | +842.9% | 126.21 ms |
| Idle memory | 6.7 MB | 6.7 MiB | — | 8.9 MiB |
| Warm search with cached NZBCheck | 11.5 ms (live deployment) | 41.4 ms | — | 36.2 ms |

Cached searches are slower than both the December result and this morning's earlier build. The current build sent 236 Redis commands per warm search, compared with 175 for `08f5847` in this rerun. This is a performance regression. The current add-on uses less memory during the side-by-side rerun.

### Follow-up A/B (2027-01-01 evening)

The same mock benchmark (mock Redis, 50 mock releases, no indexer searches) was run back to back on the same VM, alternating builds over 3 rounds:

| Build | Warm search median | Redis commands per warm search |
|---|---:|---:|
| December image (`latest`) | 17.3–17.9 ms | — |
| `08f5847` | 24.2–26.0 ms | about 175 |
| `7faf77e`, `03a6513`, `b948225` | 30.8–33.6 ms | about 236 |
| Fixed build | 11.96–12.32 ms | about 41 |

The December image itself measures about 17.5 ms in this environment, so the 3.08 ms December figure reflects a different measurement setup rather than a change in the code. The real regression starts at `7faf77e`: warm searches re-queried status keys that do not exist in Redis on every request, because the in-process cache stored hits but not misses. The fix remembers missing keys locally for 5 seconds and clears that entry when this process writes or deletes the key, so a status written by this add-on is visible immediately. Responses were identical to the unfixed build apart from the random listen port in playback URLs.

Real deployment tests with indexers and a Usenet provider were not rerun. The streaming server's mock NZB measurements are in [stremio-server-rs BENCHMARK.md](https://github.com/mkcfdc/stremio-server-rs/blob/main/BENCHMARK.md#nzb-streaming).

## Notes

- Cold search time depends almost entirely on how fast your indexers answer. The add-on returns partial results after 4 s and stops waiting on indexers at 6 s.
- Releases whose articles have expired from your provider can't be streamed by either version. The Rust add-on plays a short fallback video and moves those releases to the bottom next time.
- Playback time depends on your Usenet provider, the number of connections you allow, and your network.
