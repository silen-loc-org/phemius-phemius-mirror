# Slices: Reuse chat library snapshot

## Slice 1 — Request-scoped session reuse

Add the lazy session container and pass it through agent tool execution. Instantiate it once per chat request and once per direct SQL request. Keep the current row-insert implementation in this slice. Prove repeated tool calls in one session use the same snapshot and independently created sessions see fresh source data. Run the relevant Rust tests.

## Slice 2 — Bulk appender and measured/documented behavior

Replace prepared per-row inserts with `Appender::append_rows`, preserving nullable metadata, guest visibility, row caps, and all query results. Add an ignored Criterion test comparing Appender with the previous insert path, run the full test suite and the benchmark in release mode for 20,000 rows, then update `README.md` and `docs/agent-sql.md` to describe the request-scoped lifecycle.
