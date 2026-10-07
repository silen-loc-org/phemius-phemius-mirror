use super::*;
use crate::db;
use duckdb::{Connection, params_from_iter};
use std::{fs, path::PathBuf};
use uuid::Uuid;

/// Builds a small source library with the same schema as the live database.
fn library() -> Connection {
    let library = Connection::open_in_memory().expect("open source library");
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
                status VARCHAR NOT NULL DEFAULT 'ready'
            );",
        )
        .expect("create songs table");
    db::migrate(&library).expect("migrate source database");
    let insert = "INSERT INTO songs VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ? )";
    let audio: Vec<u8> = vec![0x66, 0x4c, 0x61, 0x43];
    for (id, title, artist, album, year, status) in [
        (
            "song-1",
            "Blue in Green",
            "Miles Davis",
            "Kind of Blue",
            1959_i16,
            "ready",
        ),
        (
            "song-2",
            "So What",
            "Miles Davis",
            "Kind of Blue",
            1959_i16,
            "ready",
        ),
        (
            "song-3",
            "Naima",
            "John Coltrane",
            "Blue Train",
            1957_i16,
            "processing",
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
                    ]
                    .iter()
                    .map(|value| value as &dyn duckdb::ToSql),
                ),
            )
            .expect("seed a song");
    }
    library
}

fn cache_path() -> PathBuf {
    std::env::temp_dir().join(format!("phemius-agent-cache-{}.duckdb", Uuid::new_v4()))
}

fn run(cache: &AgentSongCache, library: &Connection, sql: &str) -> Json {
    cache.sync(library).expect("synchronize metadata cache");
    query_songs(cache, sql).expect("run cached query")
}

fn remove_cache(path: &PathBuf) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(format!("{}.wal", path.display()));
    let _ = fs::remove_dir_all(format!("{}.tmp", path.display()));
}

#[test]
fn queries_use_a_file_backed_copy_of_ready_track_metadata() {
    let library = library();
    let path = cache_path();
    let cache = AgentSongCache::new(path.to_string_lossy().into_owned());
    let result = run(
        &cache,
        &library,
        "SELECT title, artist FROM songs WHERE artist = 'Miles Davis' ORDER BY title",
    );

    assert_eq!(result["columns"], json!(["title", "artist"]));
    assert_eq!(
        result["rows"],
        json!([["Blue in Green", "Miles Davis"], ["So What", "Miles Davis"]])
    );
    assert_eq!(result["row_count"], 2);
    assert_eq!(result["truncated"], false);

    let all = run(&cache, &library, "SELECT * FROM songs LIMIT 1");
    assert_eq!(
        all["columns"],
        json!(["title", "artist", "album", "year", "genre"])
    );
    assert_eq!(
        all["rows"][0],
        json!(["Blue in Green", "Miles Davis", "Kind of Blue", 1959, "Jazz"])
    );

    let schema = songs_schema(&cache).expect("read cache schema");
    assert_eq!(schema["tables"][0]["row_count"], 2);
    drop(cache);
    remove_cache(&path);
}

#[test]
fn only_public_metadata_is_exposed_and_processing_songs_are_omitted() {
    let library = library();
    let path = cache_path();
    let cache = AgentSongCache::new(path.to_string_lossy().into_owned());
    run(&cache, &library, "SELECT * FROM songs LIMIT 1");

    for technical_column in ["id", "uploaded_by", "uploaded_at", "status", "audio"] {
        let query = format!("SELECT {technical_column} FROM songs");
        assert!(query_songs(&cache, &query).is_err());
    }
    let incomplete = query_songs(&cache, "SELECT title FROM songs WHERE title = 'Naima'")
        .expect("query ready-track cache");
    assert_eq!(incomplete["row_count"], 0);

    drop(cache);
    remove_cache(&path);
}

#[test]
fn cache_survives_restart_and_applies_outbox_changes() {
    let mut library = library();
    let path = cache_path();
    {
        let cache = AgentSongCache::new(path.to_string_lossy().into_owned());
        let initial = run(&cache, &library, "SELECT count(*) FROM songs");
        assert_eq!(initial["rows"], json!([[2]]));
    }

    let tx = library.transaction().expect("begin source update");
    tx.execute(
        "UPDATE songs SET title='Blue in Green (Remastered)' WHERE id='song-1'",
        [],
    )
    .expect("update source song");
    db::record_agent_song_change(&tx, "song-1").expect("record update");
    tx.execute("DELETE FROM songs WHERE id='song-2'", [])
        .expect("delete source song");
    db::record_agent_song_change(&tx, "song-2").expect("record deletion");
    tx.commit().expect("commit source changes");

    let cache = AgentSongCache::new(path.to_string_lossy().into_owned());
    let updated = run(&cache, &library, "SELECT title FROM songs ORDER BY title");
    assert_eq!(updated["rows"], json!([["Blue in Green (Remastered)"]]));
    assert_eq!(updated["row_count"], 1);

    drop(cache);
    remove_cache(&path);
}

#[test]
fn writes_and_file_access_are_refused_before_duckdb_is_asked() {
    let library = library();
    let path = cache_path();
    let cache = AgentSongCache::new(path.to_string_lossy().into_owned());
    run(&cache, &library, "SELECT count(*) FROM songs");
    for sql in [
        "DELETE FROM songs",
        "SELECT 1; DROP TABLE songs",
        "SELECT * FROM read_csv('/etc/passwd')",
        "SELECT * FROM _phemius_agent_song_base",
    ] {
        assert!(query_songs(&cache, sql).is_err(), "{sql} should be refused");
    }

    let remaining: i64 = library
        .query_row("SELECT count(*) FROM songs", [], |row| row.get(0))
        .expect("count source songs");
    assert_eq!(remaining, 3);
    drop(cache);
    remove_cache(&path);
}
