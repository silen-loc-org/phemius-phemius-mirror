# Agent SQL: how it works

The agent can use SQL to answer questions about the music library.
It does not run model-written SQL against the persistent library database: queries are checked first, run against a fresh in-memory copy of a subset of the library, and the copy is discarded after the call.

## Request path

The system prompt describes two tools. `db_discovery` reports the schema the model may query; `db_query` requests one SQL statement. The model chooses whether the question needs a tool, and its reply must identify one of those tools in JSON.

Signed-in users can also open the **SQL** tab beside Chat to write and run a query directly. It calls the same `db_query` implementation as the agent, so the parser checks, temporary sandbox, exposed columns, and result cap are identical; the SQL tab does not connect to the persistent library database.

```mermaid
flowchart LR
    A[User asks about the library]
    A --> B{Model chooses a tool<br/><i>not deterministic</i>}

    B --> C[db_discovery]
    B --> D[db_query + SQL<br/><i>model-generated; not deterministic</i>]

    subgraph DET1[DETERMINISTIC]
        direction LR
        C --> E[Schema lookup]
        D --> F[Parse + AST guard]

        F --> G[Refuse]
        F --> H[Accept]

        E --> I
        H --> I[Fresh in-memory DuckDB<br/><b>Copy ready-track metadata only</b>]
    end

    I --> J[Schema / query result]
    J --> K[Capped JSON to model]

    subgraph DET2[DETERMINISTIC]
        direction LR
        K
    end

    K --> L[Final answer<br/><i>not deterministic</i>]

    classDef default fill:#ffffff,stroke:#333333,color:#111111,stroke-width:1.5px;
    style DET1 fill:#ffffff,stroke:#333333,stroke-width:1.5px
    style DET2 fill:#ffffff,stroke:#333333,stroke-width:1.5px
```

The separators mark the part the application can enforce and test: requests from the model are untrusted input, while SQL validation, sandboxing, and result caps are deterministic code. The model's final wording remains non-deterministic.

For `db_query`, the Rust code passes the SQL through `guard_read_only_sql` before DuckDB prepares it. Each database tool runs on Actix's blocking pool. A turn can make up to eight tool calls before the model is asked to answer with what it has.

Example query the model might request:

```sql
SELECT title, artist
FROM songs
WHERE artist ILIKE '%Miles Davis%'
ORDER BY title
LIMIT 20
```

## SQL validation and injection safeguards

- **The parser checks the whole statement.** Empty SQL, SQL over 8,000 bytes, parse failures, and anything other than exactly one statement are rejected. A DuckDB-oriented dialect parses the input, then an AST visitor checks nested queries, subqueries, CTEs, and expressions as well as the top-level statement. Writes and other non-read-only statements are refused.

The model prompt is guidance, not the security boundary. The parser and sandbox enforce the restrictions even when a user asks the model to ignore its instructions. This is defense in depth, not a guarantee against bugs in the parser or database engine; keep the policy and DuckDB version reviewed as they evolve.

## What the sandbox exposes

- Every tool call creates a new in-memory DuckDB with external access disabled and a 500 MB memory limit.
- It copies only ready tracks, capped at 20,000 rows, and only these user-facing columns: `title`, `artist`, `album`, `year`, and `genre`.
- Internals are not copied
- Query results contain at most 200 rows.
- The temporary database is dropped after the tool returns.
