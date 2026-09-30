# Phemius

Phemius is a private, invite-based music library with a simple chat landing page. Add audio files with their track metadata, search across titles, artists, albums, and genres, and play tracks in the browser. Uploads are decoded and converted to FLAC in a background task. Only the FLAC audio is retained, stored as a BLOB alongside the searchable tag index in DuckDB.

## Run locally

Install the tools in `mise.toml`, then start the application:

```sh
mise install
mise run run
```

The app listens at <http://localhost:9080>. To create an account, visit `/auth/invites`, enter the configured `INVITE_SECRET`, and open the one-time invite URL it generates. Login and account creation use Argon2 password hashes. Set `SESSION_SECRET` to a stable value to preserve sessions across restarts.

## Docker

The release image runs as an unprivileged user, listens on port 80, and persists DuckDB (including FLAC BLOBs) in `/data`.

```sh
printf 'SESSION_SECRET=%s\n' "$(openssl rand -hex 64)" > .env
printf 'INVITE_SECRET=%s\n' "$(openssl rand -hex 32)" >> .env
docker build -t phemius .
docker run -d --name phemius --restart unless-stopped \
  -p 8080:80 \
  -v phemius-data:/data \
  --env-file .env \
  phemius
```

The service is available at <http://localhost:8080>; `/up` is the health endpoint. Back up the `phemius-data` volume to preserve the accounts and music library.

## Environment variables

| Variable | Default | Description |
| --- | --- | --- |
| `PORT` | `8080` (Docker: `80`) | TCP port for the HTTP server. |
| `DB_PATH` | `phemius.duckdb` (Docker: `/data/phemius.duckdb`) | DuckDB database file. Store it on persistent storage in deployed environments. Converted FLAC bytes are stored as DuckDB BLOBs in this database. |
| `SESSION_SECRET` | Generated on startup | Stable secret of at least 64 bytes used to encrypt/sign the session cookie. Generate with `openssl rand -hex 64`. If omitted, active sessions expire when the process restarts. |
| `INVITE_SECRET` | Unset | Enables `/auth/invites` to create one-time signup links. The secret is entered on that page; an empty or unset value disables invites and signup. |
| `RESET_DB` | `false` | Set exactly to `true` to delete the file at `DB_PATH` on startup. Destructive; do not enable with production data. |
| `COOKIE_SECURE` | `false` | Set to `true` when serving behind HTTPS so session cookies are only sent over secure connections. |
| `INFERENCE_API` | `https://opencode.ai/inference` | Base URL for the OpenCode Console inference API. The server initializes a reusable HTTP client with this URL. |
| `INFERENCE_API_KEY` | Unset | Optional service account key sent as a Bearer token by the inference client. Create a key in the OpenCode Console. |

The chat screen is currently a placeholder; sending messages and calling inference are not implemented yet. Keep `.env` private. `RESET_DB=true` only removes the DuckDB database file at startup and should only be used for disposable local data.
