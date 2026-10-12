# Architecture: Reuse chat library snapshot

## Fit

- `agent::turn::run_turn` creates a request-scoped tool session and shares it across that turn's sequential library tool calls.
- `agent::tools::ToolCall::execute` continues to run DuckDB work on Actix's blocking pool, using the shared session to lazily create and then reuse one sandbox.
- `agent::tools::database::sandbox::MusicSandbox` remains an in-memory, external-access-disabled, read-only query target. Its initial metadata load uses DuckDB's Appender API (`append_rows`) instead of a prepared `INSERT` executed once per row.
- The `/sql` handler creates its own session for its HTTP request and runs its single direct query through the same tool path. No session or sandbox is stored in global application state.

## Endpoints

None.

## Data

No persistent data or schema changes. On first library-tool use in a request, copy the same visible ready-track metadata into one in-memory sandbox, applying the existing guest visibility filter. Later tool calls in that request query the same copy; the next request creates a new one.

## Flow

1. A chat request passes existing authentication and transcript validation.
2. `run_turn` creates one request-scoped tool session.
3. The first database tool call runs on the blocking pool, opens the library, copies eligible metadata into a new sandbox through DuckDB Appender bulk insertion, and runs the guarded query.
4. Further tool calls in that request run their guarded query against the same sandbox, without reopening or recopying the library.
5. The request ends and drops the session and in-memory database. A later request starts with a fresh copy.
6. The `/sql` route uses the same mechanism but makes only one tool call, so its behavior remains equivalent.

## External

None. The locked DuckDB crate version is 1.10505.0 and its source exposes `Appender::append_rows` and `appender_params_from_iter`; use the latter to append dynamically typed `DuckValue` rows.
