#!/bin/sh
set -e

# Phemius stores its DuckDB database (including FLAC audio BLOBs) in the
# directory given by DB_PATH, which defaults to /storage/phemius.duckdb in the
# image and can be overridden at runtime. That directory is typically a
# persistent volume or bind mount that starts out owned by root, while the
# server runs as the unprivileged `phemius` user. DuckDB must be able to create
# and write the database and its write-ahead log, so when the container starts
# as root we take ownership of that directory and then drop privileges before
# starting the server.
if [ "$(id -u)" = "0" ]; then
    if [ -n "${DB_PATH:-}" ]; then
        data_dir=$(dirname "$DB_PATH")
        mkdir -p "$data_dir"
        chown -R phemius:phemius "$data_dir"
    fi
    exec gosu phemius /app/phemius "$@"
fi

exec /app/phemius "$@"
