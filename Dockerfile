# syntax=docker/dockerfile:1
FROM rust:alpine AS builder
RUN apk add --no-cache musl-dev pkgconfig
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY assets ./assets
COPY src ./src
RUN cargo build --release --locked

FROM alpine:3.21
# /data is created and owned by the service user so a fresh named volume is writable.
RUN apk add --no-cache ca-certificates && adduser -D -u 1000 app \
    && mkdir -p /data && chown app:app /data
WORKDIR /data
COPY --from=builder /app/target/release/usenetstreamer-rs /usr/local/bin/usenetstreamer-rs
USER app
ENV DB_PATH=/data/nzb_indexers.db PORT=7000
EXPOSE 7000 7443
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/usenetstreamer-rs"]
