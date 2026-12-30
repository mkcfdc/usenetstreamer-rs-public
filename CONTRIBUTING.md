# Contributing

Thanks for your interest in `usenetstreamer-rs`.

## Development

Requires current stable Rust (1.89 or newer for the locked dependencies). Redis is optional for the tests; they use in-memory fallbacks or mock Redis servers.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Please make sure all three pass before opening a pull request, and add tests for behaviour changes.

## Guidelines

- Keep changes focused and describe the user-visible effect in the pull request.
- Keep the Stremio routes, manifest format, SQLite schema and Redis key layout compatible with UsenetStreamer unless a change is clearly documented.
- Private mode must keep Usenet credentials and indexer API keys out of stream responses and logs.
- Do not commit secrets, API keys, provider credentials, NZB files, databases, logs, or captured indexer responses. Use mock indexers in tests.
- Keep source files focused; split large modules rather than growing them.

## License

By contributing, you agree that your contributions are licensed under the ISC License, without additional terms.
