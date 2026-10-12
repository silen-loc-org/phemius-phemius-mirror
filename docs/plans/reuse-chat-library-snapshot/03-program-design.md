# Program Design: Reuse chat library snapshot

## Files

- `src/agent/tools/database/sandbox/mod.rs` — add a cloneable, lazy request-scoped sandbox session; use DuckDB Appender bulk insertion when building its sandbox.
- `src/agent/tools/database/sandbox/tests.rs` — cover copied data, guest filtering, request-session reuse, fresh data in a new session, null metadata, and an ignored Criterion comparison benchmark.
- `src/agent/tools/database/mod.rs` — re-export the session for the agent tool layer.
- `src/agent/tools/mod.rs` — require a session when executing a tool and dispatch queries through it on the blocking pool.
- `src/agent/turn.rs` — create one session per agent turn/request and pass it to sequential tool calls.
- `src/sql.rs` — create a request-local session for its single direct query.
- `docs/agent-sql.md` — document lazy creation and reuse within one request, with disposal at request end.
- `README.md` — correct the sandbox lifecycle description.
- `Cargo.toml` and `Cargo.lock` — add Criterion as a development-only dependency for the opt-in benchmark test.

## Types & signatures

```rust
#[derive(Clone, Default)]
pub struct SandboxSession {
    sandbox: Arc<Mutex<Option<MusicSandbox>>>,
}

impl SandboxSession {
    pub fn query_songs(
        &self,
        library: &Connection,
        sql: &str,
        guest: bool,
    ) -> Result<Json>;

    pub fn songs_schema(
        &self,
        library: &Connection,
        guest: bool,
    ) -> Result<Json>;
}

impl ToolCall {
    pub async fn execute(
        self,
        state: &Data<AppState>,
        guest: bool,
        session: &SandboxSession,
    ) -> ToolOutput;
}
```

`SandboxSession` lazily creates its `MusicSandbox` on the first call while holding its mutex, then runs subsequent guarded queries against that same connection. Each use remains on the blocking pool. The per-session mutex protects the non-`Sync` DuckDB connection; `Connection` is `Send` in the locked crate version.

During `MusicSandbox::copy_from`, read eligible source rows into a bounded `Vec<Vec<DuckValue>>`, create one appender, call `append_rows` with `appender_params_from_iter` for each dynamic row, then explicitly `flush` and drop the appender before querying.

## Call stack

### Chat request

`chat::chat` → `chat_response_stream` → `agent::run_turn` (create one `SandboxSession`) → model requests a tool → `ToolCall::execute` (clone session into `web::block`) → acquire library connection → session creates the sandbox only if empty → guarded query/schema call. Later tool calls in the same `run_turn` use the same session. Request completion drops the session.

### Direct SQL request

`sql::query` → create one `SandboxSession` → `ToolCall::execute` → `web::block` → initialize the request's fresh sandbox → guarded query → drop session after rendering.

## Test plan

- `a_query_runs_against_a_copy_of_the_music_tables` — same visible columns, values, and result caps after Appender migration.
- `appender_copy_preserves_null_metadata_and_guest_filtering` — nullable year values and guest visibility are preserved.
- `a_sandbox_session_reuses_its_snapshot_within_a_request` — mutate the source after the first query; the same session sees its original snapshot, while a new session sees the mutation.
- `sandbox_sessions_do_not_share_state` — two independently created sessions cannot see one another's in-memory databases.
- Existing SQL guard, schema, audio exclusion, row-cap, and tool execution tests — remain passing.
- An ignored Criterion benchmark compares the production Appender copy against a test-only implementation of the current prepared-insert copy for 20,000 rows. Run it in release mode; record estimates and confirm the approved 25% target without adding a timing-sensitive default CI assertion.

## Least confident decisions

1. The DuckDB Appender API should reduce copy CPU enough to meet the 25% setup-time target; verify with the opt-in release-mode Criterion comparison, not a flaky default test threshold.
2. A request-local sandbox intentionally gives all tool calls in one answer a consistent snapshot; intervening library changes become visible on the next request.
3. The blocking-pool closure can safely clone the session because the sandbox connection is `Send` and guarded by a mutex; compile and test this boundary.
