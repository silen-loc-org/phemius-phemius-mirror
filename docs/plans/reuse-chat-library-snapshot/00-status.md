# Status: Reuse chat library snapshot

- Gate 1 — Product: APPROVED 2026-10-12
- Gate 2 — Architecture: APPROVED 2026-10-12
- Gate 3 — Program Design: APPROVED 2026-10-12
- Gate 4 — Slice plan: APPROVED 2026-10-12

## Slices

- [x] Slice 1 — Wire a request-scoped sandbox session through chat and SQL tool execution; prove same-request reuse and cross-request freshness. (`cargo test`: 87 passed.)
- [x] Slice 2 — Populate sandboxes with DuckDB Appender bulk insertion; verify behavior, benchmark 20,000 rows, and update lifecycle docs. (`cargo test`: 89 passed, 1 ignored; `cargo clippy --all-targets -- -D warnings`: passed.)

## Notes for a fresh session

This is a backend performance optimization for agent-driven library lookups. Reuse one fresh sandbox only within a single Actix request; never share it across requests. Populate each sandbox with DuckDB Appender bulk inserts instead of per-row inserts. The locked DuckDB crate version supports `Appender::append_rows` and `appender_params_from_iter`. The direct SQL workspace retains its existing behavior.

The release Criterion comparison on 20,000 rows measured prepared inserts at 1.4756–1.5156 s (mean 1.4944 s) and Appender at 25.402–25.696 ms (mean 25.532 ms), about 58.5x faster / 98.3% lower setup time on this machine. Re-run with `cargo test --release benchmark_sandbox_copy_20k -- --ignored --nocapture`; these timings are machine-specific.
