use super::*;
use criterion::{Criterion, Throughput};
use duckdb::params_from_iter;
use std::{hint::black_box, time::Duration};

/// Builds a small library database for the sandbox tests.
fn library() -> Connection {
    let library = Connection::open_in_memory().expect("open the library");
    library
        .execute_batch(
            "CREATE TABLE songs (
                    id VARCHAR PRIMARY KEY,
                    title VARCHAR NOT NULL,
                    artist VARCHAR NOT NULL,
                    album VARCHAR NOT NULL,
                    year SMALLINT,
                    genre VARCHAR NOT NULL,
                    audio BLOB NOT NULL,
                    uploaded_by VARCHAR NOT NULL,
                    uploaded_at VARCHAR NOT NULL,
                    status VARCHAR NOT NULL DEFAULT 'ready',
                    profanity BOOLEAN
                );",
        )
        .expect("create the songs table");
    // Audio is inserted from Rust, the way uploads store it, so the blob
    // holds real bytes rather than a SQL literal.
    let insert = "INSERT INTO songs VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
    let audio: Vec<u8> = vec![0x66, 0x4c, 0x61, 0x43];
    for (id, title, artist, album, year, status, profanity) in [
        (
            "song-1",
            "Blue in Green",
            "Miles Davis",
            "Kind of Blue",
            1959_i16,
            "ready",
            false,
        ),
        (
            "song-2",
            "So What",
            "Miles Davis",
            "Kind of Blue",
            1959_i16,
            "ready",
            true,
        ),
        (
            "song-3",
            "Naima",
            "John Coltrane",
            "Blue Train",
            1957_i16,
            "processing",
            false,
        ),
    ] {
        library
            .execute(
                insert,
                params_from_iter(
                    [
                        &id as &dyn duckdb::ToSql,
                        &title,
                        &artist,
                        &album,
                        &year,
                        &"Jazz",
                        &audio,
                        &"user-1",
                        &"2026-01-01",
                        &status,
                        &profanity,
                    ]
                    .iter()
                    .map(|value| value as &dyn duckdb::ToSql),
                ),
            )
            .expect("seed the song");
    }
    library
}

/// A library with enough ready tracks to exercise the sandbox copy cap.
fn library_with_twenty_thousand_ready_tracks() -> Connection {
    let library = library();
    let mut appender = library.appender("songs").expect("open the source appender");
    appender
        .append_rows((0..MAX_COPIED_ROWS).map(|index| {
            (
                format!("benchmark-{index}"),
                format!("Track {index}"),
                "Benchmark Artist",
                "Benchmark Album",
                2024_i16,
                "Jazz",
                vec![0x66, 0x4c, 0x61, 0x43],
                "user-1",
                "2026-01-01",
                "ready",
                false,
            )
        }))
        .expect("append benchmark tracks");
    appender.flush().expect("flush benchmark tracks");
    drop(appender);
    library
}

/// The pre-Appender sandbox copy, retained only as a Criterion comparison.
fn copy_with_prepared_row_inserts(library: &Connection) -> anyhow::Result<Connection> {
    let config = Config::default()
        .max_memory("500MB")
        .context("could not set max memory")?
        .enable_external_access(false)
        .context("disabling external access in the benchmark sandbox")?;
    let connection =
        Connection::open_in_memory_with_flags(config).context("opening the benchmark sandbox")?;
    let columns = SONG_COLUMNS
        .iter()
        .map(|(name, data_type)| format!("{name} {data_type}"))
        .collect::<Vec<_>>()
        .join(", ");
    connection.execute_batch(&format!("CREATE TABLE songs ({columns});"))?;

    let select = SONG_COLUMNS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut read = library.prepare(&format!(
        "SELECT {select} FROM songs WHERE status = 'ready' LIMIT {MAX_COPIED_ROWS}"
    ))?;
    let mut rows = read.query([])?;
    let placeholders = SONG_COLUMNS
        .iter()
        .enumerate()
        .map(|(index, _)| format!("?{}", index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let mut insert = connection.prepare(&format!("INSERT INTO songs VALUES ({placeholders})"))?;
    while let Some(row) = rows.next()? {
        let values = (0..SONG_COLUMNS.len())
            .map(|index| row.get::<usize, DuckValue>(index))
            .collect::<duckdb::Result<Vec<_>>>()?;
        insert.execute(params_from_iter(values))?;
    }
    drop(insert);
    drop(rows);
    drop(read);
    Ok(connection)
}

/// Run with `cargo test --release benchmark_sandbox_copy_20k -- --ignored --nocapture`.
#[test]
#[ignore = "manual Criterion performance comparison"]
fn benchmark_sandbox_copy_20k() {
    let library = library_with_twenty_thousand_ready_tracks();
    let mut criterion = Criterion::default()
        .without_plots()
        .sample_size(10)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    let mut group = criterion.benchmark_group("sandbox-copy-20k");
    group.throughput(Throughput::Elements(MAX_COPIED_ROWS as u64));
    group.bench_function("prepared-row-inserts", |bencher| {
        bencher.iter(|| {
            let copy =
                copy_with_prepared_row_inserts(&library).expect("copy with prepared row inserts");
            black_box(&copy);
            drop(copy);
        });
    });
    group.bench_function("duckdb-appender", |bencher| {
        bencher.iter(|| {
            let copy = MusicSandbox::copy_from(&library, false).expect("copy with appender");
            black_box(&copy);
            drop(copy);
        });
    });
    group.finish();
    criterion.final_summary();
}

#[test]
fn a_query_runs_against_a_copy_of_the_music_tables() {
    let library = library();
    let result = query_songs(
        &library,
        "SELECT title, artist FROM songs WHERE artist = 'Miles Davis' ORDER BY title",
        false,
    )
    .expect("run the query");

    assert_eq!(result["columns"], json!(["title", "artist"]));
    assert_eq!(
        result["rows"],
        json!([["Blue in Green", "Miles Davis"], ["So What", "Miles Davis"]])
    );
    assert_eq!(result["row_count"], 2);
    assert_eq!(result["truncated"], false);
}

#[test]
fn the_agent_copy_contains_only_user_facing_track_metadata() {
    let library = library();
    let result = query_songs(&library, "SELECT * FROM songs LIMIT 1", false)
        .expect("read the copied track metadata");
    assert_eq!(
        result["columns"],
        json!(["title", "artist", "album", "year", "genre"])
    );
    assert_eq!(
        result["rows"][0],
        json!(["Blue in Green", "Miles Davis", "Kind of Blue", 1959, "Jazz"])
    );

    for technical_column in ["id", "uploaded_by", "uploaded_at", "status", "audio_bytes"] {
        let query = format!("SELECT {technical_column} FROM songs");
        assert!(
            query_songs(&library, &query, false).is_err(),
            "{technical_column} should not be exposed"
        );
    }

    let incomplete = query_songs(
        &library,
        "SELECT title FROM songs WHERE title = 'Naima'",
        false,
    )
    .expect("query the ready-track copy");
    assert_eq!(incomplete["row_count"], 0);
}

#[test]
fn appender_copy_preserves_null_metadata_and_guest_filtering() {
    let library = library();
    library
        .execute(
            "UPDATE songs SET year = NULL WHERE title = 'Blue in Green'",
            [],
        )
        .expect("clear one track year");

    let result = query_songs(
        &library,
        "SELECT title, year FROM songs WHERE title = 'Blue in Green'",
        false,
    )
    .expect("query nullable metadata through the appender copy");
    assert_eq!(result["rows"], json!([["Blue in Green", null]]));

    let guest = query_songs(&library, "SELECT title FROM songs ORDER BY title", true)
        .expect("query the guest-filtered appender copy");
    assert_eq!(guest["rows"], json!([["Blue in Green"]]));
}

#[test]
fn appender_copy_respects_the_twenty_thousand_row_cap() {
    let library = library_with_twenty_thousand_ready_tracks();
    let result = query_songs(&library, "SELECT count(*) FROM songs", false)
        .expect("query the capped appender copy");

    assert_eq!(result["rows"], json!([[MAX_COPIED_ROWS]]));
}

#[test]
fn the_schema_tool_reports_the_music_tables() {
    let library = library();
    let schema = songs_schema(&library, false).expect("read the schema");

    assert_eq!(schema["tables"][0]["table"], "songs");
    assert_eq!(schema["tables"][0]["row_count"], 2);
    let names = schema["tables"][0]["columns"]
        .as_array()
        .expect("columns are a list")
        .iter()
        .filter_map(|column| column["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["title", "artist", "album", "year", "genre"]);
}

#[test]
fn writes_and_files_are_refused_before_duckdb_is_asked() {
    let library = library();
    for sql in [
        "DELETE FROM songs",
        "SELECT 1; DROP TABLE songs",
        "SELECT * FROM read_csv('/etc/passwd')",
    ] {
        assert!(
            query_songs(&library, sql, false).is_err(),
            "{sql} should be refused"
        );
    }
    // The library is untouched by the refused statements.
    let remaining: i64 = library
        .query_row("SELECT count(*) FROM songs", [], |row| row.get(0))
        .expect("count the songs");
    assert_eq!(remaining, 3);
}

#[test]
fn the_sandbox_does_not_survive_the_call() {
    let library = library();
    query_songs(&library, "SELECT count(*) FROM songs", false).expect("run the query");
    // A second call gets a fresh copy, so nothing from the first is kept.
    let result = query_songs(&library, "SELECT count(*) FROM songs", false).expect("run again");
    assert_eq!(result["rows"], json!([[2]]), "{result}");
}

#[test]
fn a_sandbox_session_reuses_its_snapshot_within_a_request() {
    let library = library();
    let session = SandboxSession::default();

    let initial = session
        .query_songs(&library, "SELECT count(*) FROM songs", false)
        .expect("query the initial snapshot");
    assert_eq!(initial["rows"], json!([[2]]));

    library
        .execute(
            "UPDATE songs SET status = 'ready' WHERE title = 'Naima'",
            [],
        )
        .expect("make one more track ready in the source library");

    let reused = session
        .query_songs(&library, "SELECT count(*) FROM songs", false)
        .expect("query the request snapshot again");
    assert_eq!(reused["rows"], json!([[2]]));

    let next_request = SandboxSession::default()
        .query_songs(&library, "SELECT count(*) FROM songs", false)
        .expect("query from a fresh request snapshot");
    assert_eq!(next_request["rows"], json!([[3]]));
}

#[test]
fn guest_sandbox_excludes_songs_flagged_for_profanity() {
    let library = library();
    let result = query_songs(&library, "SELECT title FROM songs ORDER BY title", true)
        .expect("query the guest sandbox");
    assert_eq!(result["rows"], json!([["Blue in Green"]]));
    assert_eq!(result["row_count"], 1);

    let permanent_user = query_songs(&library, "SELECT count(*) FROM songs", false)
        .expect("query the permanent-user sandbox");
    assert_eq!(permanent_user["rows"], json!([[2]]));
}
