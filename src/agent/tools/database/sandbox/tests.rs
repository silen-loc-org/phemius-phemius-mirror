use super::*;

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
