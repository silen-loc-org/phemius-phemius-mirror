# Phemius

Phemius is a private, invite-based music library with a simple chat landing page. Add audio files with their track metadata, search across titles, artists, albums, and genres, and play tracks in the browser. Uploads are decoded and converted to FLAC in a background task. Only the FLAC audio is retained, stored as a BLOB alongside the searchable tag index in DuckDB.

## Run locally

Install the tools in `mise.toml`, then start the application:

```sh
mise install
mise run run
```

The app listens at <http://localhost:9080>. Signup always asks for a username and a one-time invitation; it does not assign admin privileges. Set `ADMIN_USERNAME` to the username that should administer the library. For first-time setup, configure `INVITE_SECRET`, visit `/auth/invites`, and use it to generate an invitation before creating the first account. Once signed in as the configured admin, use the Users tab in `/debug` to invite guests: choose an access duration from 1 hour to 30 days, then display and share the generated QR code. Every scan creates a separate guest account and session under a random username, so guests do not share an account. The pass can be used by multiple people and expires at the selected time; guest accounts and their signed-in sessions expire then as well. The same page can still generate permanent-account signup links; each signup link expires after 24 hours. Configure `INVITE_SECRET` as a recovery path: anyone with it can create a permanent signup invitation even when the admin cannot sign in. To make the new rescue account the administrator, set `ADMIN_USERNAME` to its username and restart the app. `mise.toml` enables `RESET_DB`, which instead seeds the configured admin username with the development password `admin`. Login and account creation use Argon2 password hashes. Set `SESSION_SECRET` to a stable value to preserve sessions across restarts.

## Docker

The release image runs as an unprivileged user, listens on port 80, and persists DuckDB (including FLAC BLOBs) in `/storage`.

```sh
printf 'SESSION_SECRET=%s\n' "$(openssl rand -hex 64)" > .env
printf 'ADMIN_USERNAME=%s\n' 'admin' >> .env
printf 'INVITE_SECRET=%s\n' "$(openssl rand -hex 32)" >> .env
printf 'DB_PATH=%s\n' '/storage/phemius.duckdb' >> .env
docker build -t phemius .
docker run -d --name phemius --restart unless-stopped \
  -p 8080:80 \
  -v phemius-data:/storage \
  --env-file .env \
  phemius
```

The service is available at <http://localhost:8080>; `/up` is the health endpoint. Back up the `phemius-data` volume to preserve the accounts and music library.

## Startup and restarts

The process binds its port and answers `/up` without touching DuckDB. The database file is opened, and the schema migration applied, on the first request that needs it. A new instance therefore starts and reports healthy while the previous instance is still running, so a restart only has to stop the old process; the next request that needs the database picks it up. Only one instance can hold a DuckDB file at a time: until the previous one exits, requests that need the database fail with a lock error naming the file, and succeed on a retry afterwards.

## Environment variables

| Variable | Default | Description |
| --- | --- | --- |
| `PORT` | `8080` (Docker: `80`) | TCP port for the HTTP server. |
| `DB_PATH` | `phemius.duckdb` | DuckDB database file. Store it on persistent storage in deployed environments (the Docker image uses `/storage/phemius.duckdb`, set at runtime). Converted FLAC bytes are stored as DuckDB BLOBs in this database. |
| `AGENT_CACHE_PATH` | `${DB_PATH}.agent-cache.duckdb` | Persistent DuckDB cache used by agent queries. It contains only ready-song metadata (title, artist, album, year, genre), is synchronized from `DB_PATH`, and can be deleted and rebuilt if needed. Keep it on persistent storage to avoid a full rebuild after each restart. |
| `SESSION_SECRET` | Generated on startup | Stable secret of at least 64 bytes used to encrypt/sign the session cookie. Generate with `openssl rand -hex 64`. If omitted, active sessions expire when the process restarts. |
| `ADMIN_USERNAME` | Unset | Username of the administrator allowed to create invitations. Signup itself only asks for a username; the account whose username matches this setting has admin privileges. Set it to an existing account's username to promote that account. |
| `INVITE_SECRET` | Unset | Credential for creating one-time signup invitations at `/auth/invites`, including during first-time setup when no admin can sign in. Keep it private. To give a rescue account admin privileges, change `ADMIN_USERNAME` to its username and restart the app. |
| `RESET_DB` | `false` | Set exactly to `true` to delete the file at `DB_PATH` and seed a login with username `ADMIN_USERNAME` (or `admin` if unset) and password `admin`. Applied when the database is first opened, not at startup. Destructive; only use for disposable local data, then change the seeded password before exposing the app. |
| `COOKIE_SECURE` | `false` | Set to `true` when serving behind HTTPS so session cookies are only sent over secure connections. |
| `INFERENCE_API` | `https://opencode.ai/inference` | Base URL for the OpenCode Console inference API. The server initializes a reusable HTTP client with this URL. |
| `GO_AI_API_KEY` | Unset | OpenCode Console service account key sent as a Bearer token by the server. Set it in `.env`; it is never exposed to the browser. `INFERENCE_API_KEY` is also accepted as a fallback. |
| `INFERENCE_MODEL` | `gpt-5-nano` | Server-side model used for chat. Users cannot select or view the model. |

The chat sends conversation turns through the server to the matching OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, or Gemini endpoint. Completed transcripts are stored in DuckDB and are available on the login-protected `/debug` page, which loads conversations in pages as you scroll. The configured admin also sees a Users tab there, where they can reset passwords or remove accounts. Keep `.env` private. `RESET_DB=true` recreates the DuckDB database and seeds the configured admin (or `admin`) with the password `admin` when the database is first opened; only use it for disposable local data.

The chat agent can answer questions about the library itself. It has two tools: `db_discovery` returns the current schema of the music tables, and `db_query` runs one SQL statement the model wrote. Model queries never touch the library database: each call copies the music tables into a fresh in-memory DuckDB that is configured with external access off (no local file or network reads), parses the statement with a hand-tuned DuckDB dialect to require a single read-only statement, runs it against the copy, and drops the in-memory database before the call returns. The `audio` blob is copied as a size, never as bytes.
