# syntax=docker/dockerfile:1

FROM rust:slim-bookworm AS builder

LABEL remote="silenloc/phemius"

WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake clang mold \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTFLAGS="-C link-arg=-fuse-ld=mold" \
    CARGO_INCREMENTAL=0 \
    CARGO_NET_RETRY=10 \
    CARGO_TERM_COLOR=always

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
COPY docs ./docs

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/app/target,sharing=locked \
    cargo build --release \
    && cp target/release/phemius /usr/local/bin/phemius

FROM debian:bookworm-slim AS runtime

WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates gosu \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system phemius \
    && useradd --system --gid phemius --home-dir /app --no-create-home phemius \
    && mkdir -p /storage \
    && chown phemius:phemius /storage

COPY --from=builder --chown=phemius:phemius /usr/local/bin/phemius /app/phemius
COPY --from=builder --chown=phemius:phemius /app/static /app/static
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

RUN chmod +x /usr/local/bin/docker-entrypoint.sh

ENV PORT=80 \
    DB_PATH=/storage/phemius.duckdb
VOLUME ["/storage"]
EXPOSE 80

ENTRYPOINT ["docker-entrypoint.sh"]
