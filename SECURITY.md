# Security policy

## Supported versions

Only the latest release and the `main` branch receive security fixes.

## Reporting a vulnerability

Please do not open a public issue for security problems. Report them privately through GitHub's private vulnerability reporting on this repository ("Security" tab, "Report a vulnerability"), if enabled. Include the version or commit, steps to reproduce, and the impact. You should receive an acknowledgement within a few days.

## Deployment notes

- The `/configure` page and the `/api/*` administration endpoints have **no authentication**. They accept only clients whose TCP peer address is private (RFC 1918), loopback, link-local, or in the Tailscale range 100.64.0.0/10; other clients get `403`. Anyone on your LAN can change settings and indexers. Run the add-on only on a trusted LAN or through a VPN, and **do not expose it to the internet**.
- When a reverse proxy or Docker port publishing sits in front of the add-on, the peer address it sees may be the proxy or the Docker bridge, which are private addresses. Do not rely on the built-in LAN check alone in those setups; bind published ports to your LAN address and do not forward them publicly.
- `ADDON_SHARED_SECRET` is the only protection on manifest, stream and NZB routes. Anyone who knows an install URL can search your indexers through the add-on. Treat install URLs as secrets.
- In private mode (default), stream responses contain no Usenet credentials and no indexer API keys. `OFFICIAL_SERVER_COMPAT=true` (experimental) puts your Usenet login in stream responses; enable it only on a trusted LAN.
- Store Usenet provider credentials on the streaming server (`STREMIO_RS_NNTP_*` or a mode-0600 `nntp_servers.json`), not in the add-on.
- The SQLite database contains indexer API keys and settings. Protect the data volume like any file with credentials.

## Logging

Stream request logs use redacted routes and hashed media IDs, so install secrets and indexer URLs should not appear in logs. If you find a case where they do, please report it as above.
