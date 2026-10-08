use super::*;
use duckdb::{Connection, params};
use uuid::Uuid;

#[test]
fn duckdb_stores_flac_blobs_and_searches_track_metadata() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![
            "song-1",
            "Blue in Green",
            "Miles Davis",
            "Kind of Blue",
            1959_i16,
            "Jazz",
            vec![0x66_u8, 0x4c, 0x61, 0x43],
            "user-1",
            "2026-01-01",
            "ready"
        ],
    )
    .expect("insert test song");

    let (results, has_more) = search_songs_page(&db, "miles", 1, false).expect("search by artist");
    assert_eq!(results.len(), 1);
    assert!(!has_more);
    assert_eq!(results[0].title, "Blue in Green");
    assert_eq!(
        search_songs_page(&db, "jazz", 1, false)
            .expect("search by genre")
            .0
            .len(),
        1
    );

    let stored_audio: Vec<u8> = db
        .query_row("SELECT audio FROM songs WHERE id = ?", ["song-1"], |row| {
            row.get(0)
        })
        .expect("read stored FLAC bytes");
    assert_eq!(stored_audio, [0x66, 0x4c, 0x61, 0x43]);
    assert_eq!(
        search_songs_page(&db, "", 1, false)
            .expect("list songs")
            .0
            .len(),
        1
    );

    let usage = song_storage_usage(&db).expect("measure song storage");
    assert_eq!(usage.song_count, 1);
    assert_eq!(usage.audio_bytes, 4);
    assert_eq!(usage.metadata_bytes, 42);
}

#[test]
fn song_storage_usage_counts_metadata_even_without_audio() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
         VALUES ('empty','Empty','Artist','',NULL, '', X'', 'user-1', '2026-01-01', 'processing')",
        [],
    )
    .expect("insert song without audio");

    let usage = song_storage_usage(&db).expect("measure song storage");
    assert_eq!(usage.song_count, 1);
    assert_eq!(usage.audio_bytes, 0);
    assert_eq!(usage.metadata_bytes, 11);
}

#[test]
fn song_storage_usage_counts_utf8_metadata_bytes() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
         VALUES ('utf8','Die Träumerin','','',NULL,'',X'', 'user-1', '2026-01-01', 'processing')",
        [],
    )
    .expect("insert song with non-ASCII metadata");

    let usage = song_storage_usage(&db).expect("measure song storage");
    assert_eq!(
        usage.metadata_bytes,
        i64::try_from("Die Träumerin".len()).expect("string length fits in i64")
    );
}

#[test]
fn song_search_pages_report_when_more_results_remain() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    for index in 0..=SONG_PAGE_SIZE {
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES (?,?, 'Artist', '', NULL, '', X'', 'user-1', '2026-01-01', 'ready')",
            params![format!("song-{index:03}"), format!("Song {index:03}")],
        )
        .expect("insert test song");
    }

    let (first_page, has_more) =
        search_songs_page(&db, "", 1, false).expect("read first song page");
    assert_eq!(first_page.len(), SONG_PAGE_SIZE);
    assert!(has_more);

    let (second_page, has_more) =
        search_songs_page(&db, "", 2, false).expect("read second song page");
    assert_eq!(second_page.len(), 1);
    assert!(!has_more);
    assert_ne!(first_page.last().unwrap().id, second_page[0].id);
}

#[test]
fn guest_song_search_hides_flagged_tracks_but_keeps_unclassified_tracks() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute_batch(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status,profanity)
         VALUES ('clean','Clean','Artist','',NULL,'',X'','user','2026-01-01','ready',FALSE),
                ('flagged','Explicit','Artist','',NULL,'',X'','user','2026-01-01','ready',TRUE),
                ('unknown','Unknown','Artist','',NULL,'',X'','user','2026-01-01','ready',NULL);",
    )
    .expect("insert classified and unclassified songs");

    let (guest_songs, _) = search_songs_page(&db, "", 1, true).expect("read guest songs");
    assert_eq!(
        guest_songs
            .iter()
            .map(|song| song.id.as_str())
            .collect::<Vec<_>>(),
        ["clean", "unknown"]
    );
    let (all_songs, _) = search_songs_page(&db, "", 1, false).expect("read all songs");
    assert_eq!(all_songs.len(), 3);
    assert!(all_songs.iter().any(|song| song.profanity == Some(true)));
}

#[test]
fn profanity_jobs_store_results_and_llm_candidates_skip_flagged_tracks() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute_batch(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
         VALUES ('flagged','Explicit','Artist','',NULL,'',X'','user','2026-01-01','ready'),
                ('safe','Instrumental','Artist','',NULL,'',X'','user','2026-01-01','ready');",
    )
    .expect("insert classification candidates");

    let candidates = profanity_candidates(&db, false).expect("read word scan candidates");
    assert_eq!(candidates.len(), 2);
    save_profanity_keyword_result(&db, "flagged", true).expect("flag profanity");
    save_profanity_keyword_result(&db, "safe", false).expect("mark safe word scan");

    let llm_candidates = profanity_candidates(&db, true).expect("read LLM candidates");
    assert_eq!(
        llm_candidates
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect::<Vec<_>>(),
        ["safe"]
    );
    save_profanity_llm_result(&db, "safe", false).expect("mark safe LLM result");

    let summary = profanity_summary(&db).expect("read profanity summary");
    assert_eq!(summary.total, 2);
    assert_eq!(summary.flagged, 1);
    assert_eq!(summary.keywords_checked, 2);
    assert_eq!(summary.llm_checked, 1);
}

#[test]
fn api_song_pages_sort_newest_first_then_by_artist_title_and_album() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    for (id, title, artist, album, uploaded_at) in [
        ("older", "Old song", "Zulu", "", "2025-12-31T23:59:00+00:00"),
        (
            "new-beta",
            "First title",
            "Beta",
            "",
            "2026-01-01T12:00:00+00:00",
        ),
        (
            "new-alpha-b",
            "Track",
            "Alpha",
            "B album",
            "2026-01-01T12:00:00+00:00",
        ),
        (
            "new-alpha-a",
            "Track",
            "Alpha",
            "A album",
            "2026-01-01T12:00:00+00:00",
        ),
    ] {
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES (?,?,?,?,NULL,'',X'','api',?,'ready')",
            params![id, title, artist, album, uploaded_at],
        )
        .expect("insert paged API song");
    }

    let (first_page, has_more) = metadata_songs_page(&db, 1, 2).expect("read first API page");
    assert_eq!(
        first_page
            .iter()
            .map(|song| song.id.as_str())
            .collect::<Vec<_>>(),
        ["new-alpha-a", "new-alpha-b"]
    );
    assert!(has_more);
    assert_eq!(first_page[0].created_at, "2026-01-01T12:00:00+00:00");

    let (second_page, has_more) = metadata_songs_page(&db, 2, 2).expect("read second API page");
    assert_eq!(
        second_page
            .iter()
            .map(|song| song.id.as_str())
            .collect::<Vec<_>>(),
        ["new-beta", "older"]
    );
    assert!(!has_more);
}

#[test]
fn conversations_persist_and_are_paged_per_user() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    let messages =
        r#"[{"role":"user","content":"Hello"},{"role":"assistant","content":"Hi there"}]"#;
    for index in 0..=CONVERSATION_PAGE_SIZE {
        save_conversation(
            &db,
            "user-1",
            &format!("conversation-{index:02}"),
            "test-model",
            messages,
        )
        .expect("save conversation");
    }
    save_conversation(&db, "user-2", "another-user", "test-model", messages)
        .expect("save another user's conversation");

    let (first_page, has_more) =
        stored_conversations(&db, "user-1", 1).expect("read first conversation page");
    assert_eq!(first_page.len(), CONVERSATION_PAGE_SIZE);
    assert!(has_more);
    assert!(first_page.iter().all(|conversation| {
        conversation.messages.contains("Hello")
            && !conversation.created_at.is_empty()
            && !conversation.updated_at.is_empty()
    }));

    let (second_page, has_more) =
        stored_conversations(&db, "user-1", 2).expect("read second conversation page");
    assert_eq!(second_page.len(), 1);
    assert!(!has_more);
    assert_eq!(
        stored_conversations(&db, "user-2", 1)
            .expect("read another user's page")
            .0
            .len(),
        1
    );
}

#[test]
fn conversations_cannot_be_overwritten_across_users() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    save_conversation(&db, "user-1", "shared-id", "test-model", "[]").expect("save owner");
    assert!(
        save_conversation(&db, "user-2", "shared-id", "test-model", "[]").is_err(),
        "a second user must not overwrite the transcript"
    );
}

#[test]
fn recovery_queries_handle_blob_audio() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    db.execute_batch(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES ('pending-with-audio','Title','Artist','',NULL,'',X'0102','user-1','2026-01-01','processing'),
                    ('pending-empty','Title','Artist','',NULL,'',X'','user-1','2026-01-01','processing');",
        )
        .expect("insert pending songs");

    let pending = pending_legacy_audio(&db).expect("load pending audio");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, "pending-with-audio");

    db.execute(
        "DELETE FROM songs WHERE status = 'processing' AND audio = X''",
        [],
    )
    .expect("remove empty pending audio");
    let remaining: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM songs WHERE status = 'processing'",
            [],
            |row| row.get(0),
        )
        .expect("count pending songs");
    assert_eq!(remaining, 1);
}

#[test]
fn lazy_database_defers_open_until_first_use_and_opens_only_once() {
    let path = std::env::temp_dir().join(format!("phemius-lazy-{}.duckdb", Uuid::new_v4()));
    let path = path.to_string_lossy().into_owned();
    let lazy = LazyDatabase::new(path.clone(), false, None);

    // Nothing is created before the first call: startup never blocks on DuckDB.
    assert!(!std::path::Path::new(&path).exists());
    lazy.open().expect("open on first use");
    assert!(std::path::Path::new(&path).exists());

    {
        let db = lazy.connection().expect("shared connection");
        db.execute(
                "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
                 VALUES ('song-1','Title','Artist','',NULL,'',X'0102','user-1','2026-01-01','ready')",
                [],
            )
            .expect("insert through the lazy connection");
    }

    // A later call reuses the same connection and still sees the data.
    let db = lazy.connection().expect("reused connection");
    let title: String = db
        .query_row("SELECT title FROM songs WHERE id = 'song-1'", [], |row| {
            row.get(0)
        })
        .expect("read row written earlier");
    assert_eq!(title, "Title");
    drop(db);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn lock_conflicts_are_recognized_in_duckdb_errors() {
    assert!(is_lock_conflict(
        "IO Error: Could not set lock on file \"phemius.duckdb\": Conflicting lock is held"
    ));
    assert!(is_lock_conflict("Conflicting lock is held in file"));
    assert!(!is_lock_conflict(
        "Catalog Error: Table with name users does not exist"
    ));
}

#[test]
fn reset_seed_creates_admin_with_hashed_password() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    seed_admin(&db, "admin").expect("seed admin");

    let (username, hash) = db
        .query_row("SELECT username,password_hash FROM users", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("read seeded admin");
    assert_eq!(username, "admin");
    assert!(crate::auth::verify_password("admin", &hash));
    assert!(!crate::auth::verify_password("wrong password", &hash));
}

#[test]
fn api_keys_store_only_hashes_and_can_be_revoked() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    store_api_key(&db, "key-1", "Importer", "secret-hash", "2026-01-01")
        .expect("store API key hash");

    assert!(api_key_is_active(&db, "secret-hash").expect("check active API key"));
    assert!(!api_key_is_active(&db, "secret").expect("reject raw API key"));
    let keys = stored_api_keys(&db).expect("list API keys");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, "Importer");
    assert!(keys[0].revoked_at.is_none());

    assert!(revoke_api_key(&db, "key-1", "2026-01-02").expect("revoke API key"));
    assert!(!api_key_is_active(&db, "secret-hash").expect("reject revoked API key"));
    assert!(!revoke_api_key(&db, "key-1", "2026-01-03").expect("do not revoke twice"));
    assert_eq!(
        stored_api_keys(&db).expect("list revoked key")[0]
            .revoked_at
            .as_deref(),
        Some("2026-01-02")
    );
}

#[test]
fn invitation_tokens_are_valid_only_before_their_expiration() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    let now = chrono::Utc::now();
    db.execute(
        "INSERT INTO invites (token,created_at,expires_at) VALUES (?,?,?),(?,?,?)",
        params![
            "expired",
            now.to_rfc3339(),
            (now - chrono::Duration::seconds(1)).to_rfc3339(),
            "active",
            now.to_rfc3339(),
            (now + chrono::Duration::days(1)).to_rfc3339(),
        ],
    )
    .expect("insert test invitations");

    let valid: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM invites WHERE expires_at::TIMESTAMPTZ > current_timestamp",
            [],
            |row| row.get(0),
        )
        .expect("count valid invitations");
    assert_eq!(valid, 1);
}

#[test]
fn guest_accounts_and_passes_expire_at_the_saved_deadline() {
    let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
    let now = chrono::Utc::now();
    db.execute(
        "INSERT INTO users (id,username,password_hash,created_at,expires_at) VALUES
             ('permanent','permanent-user','hash',? ,NULL),
             ('active-guest','active-guest','hash',?,?),
             ('expired-guest','expired-guest','hash',?,?)",
        params![
            now.to_rfc3339(),
            now.to_rfc3339(),
            (now + chrono::Duration::hours(1)).to_rfc3339(),
            now.to_rfc3339(),
            (now - chrono::Duration::seconds(1)).to_rfc3339(),
        ],
    )
    .expect("insert permanent and temporary accounts");
    db.execute(
        "INSERT INTO guest_invites (token,created_at,expires_at) VALUES
             ('active-token',?,?),
             ('expired-token',?,?)",
        params![
            now.to_rfc3339(),
            (now + chrono::Duration::hours(1)).to_rfc3339(),
            now.to_rfc3339(),
            (now - chrono::Duration::seconds(1)).to_rfc3339(),
        ],
    )
    .expect("insert guest sign-in tokens");

    let usable: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM users WHERE expires_at IS NULL OR expires_at::TIMESTAMPTZ > current_timestamp",
                [],
                |row| row.get(0),
            )
            .expect("count usable accounts");
    assert_eq!(usable, 2);

    let valid_guest_tokens: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM guest_invites WHERE expires_at::TIMESTAMPTZ > current_timestamp",
            [],
            |row| row.get(0),
        )
        .expect("count valid guest sign-in tokens");
    assert_eq!(valid_guest_tokens, 1);
}

#[test]
fn migration_adds_expiration_fields_to_existing_accounts_and_invites() {
    let db = Connection::open_in_memory().expect("open legacy in-memory DuckDB");
    db.execute_batch(
        "CREATE TABLE users (
                id VARCHAR PRIMARY KEY,
                username VARCHAR UNIQUE NOT NULL,
                email VARCHAR,
                password_hash VARCHAR NOT NULL,
                created_at VARCHAR NOT NULL
            );
            CREATE TABLE invites (token VARCHAR PRIMARY KEY, created_at VARCHAR NOT NULL);
            CREATE TABLE guest_invites (
                token VARCHAR PRIMARY KEY,
                user_id VARCHAR NOT NULL,
                created_at VARCHAR NOT NULL,
                expires_at VARCHAR NOT NULL
            );
            INSERT INTO guest_invites VALUES ('legacy-token','legacy-user','2026-01-01','2027-01-01');",
    )
    .expect("create legacy tables");

    migrate(&db).expect("migrate legacy database");
    for (table, column) in [("users", "expires_at"), ("invites", "expires_at")] {
        let columns: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = ? AND column_name = ?",
                    params![table, column],
                    |row| row.get(0),
                )
                .expect("look up migrated column");
        assert_eq!(columns, 1, "{table}.{column} should be migrated");
    }
    let guest_invites: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_name = 'guest_invites'",
            [],
            |row| row.get(0),
        )
        .expect("look up guest invites table");
    assert_eq!(guest_invites, 1);
    let legacy_user_id_column: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'guest_invites' AND column_name = 'user_id'",
            [],
            |row| row.get(0),
        )
        .expect("check the old user association was removed");
    assert_eq!(legacy_user_id_column, 0);
    let legacy_pass_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM guest_invites WHERE token = 'legacy-token' AND expires_at = '2027-01-01'",
            [],
            |row| row.get(0),
        )
        .expect("check the legacy pass was preserved");
    assert_eq!(legacy_pass_count, 1);
}

#[test]
fn migrations_are_idempotent_when_reopening_a_database() {
    let path = std::env::temp_dir().join(format!("phemius-migration-{}.duckdb", Uuid::new_v4()));
    let path = path.to_string_lossy().into_owned();
    drop(open_database(&path, false, None).expect("initialize persistent DuckDB"));
    let db = open_database(&path, false, None).expect("reopen and migrate persistent DuckDB");

    let search_index: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM duckdb_indexes() WHERE index_name = 'songs_search_idx'",
            [],
            |row| row.get(0),
        )
        .expect("look up search index after rerunning migrations");
    assert_eq!(search_index, 1);
    drop(db);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn migration_converts_song_years_to_nullable_smallints() {
    let db = Connection::open_in_memory().expect("open legacy in-memory DuckDB");
    db.execute_batch(
            "CREATE TABLE songs (
                id VARCHAR PRIMARY KEY,
                title VARCHAR NOT NULL,
                artist VARCHAR NOT NULL,
                album VARCHAR NOT NULL,
                year VARCHAR NOT NULL,
                genre VARCHAR NOT NULL,
                filename VARCHAR NOT NULL,
                audio BLOB NOT NULL,
                uploaded_by VARCHAR NOT NULL,
                uploaded_at VARCHAR NOT NULL
            );
            INSERT INTO songs VALUES
                ('known','Known','Artist','','1959','Jazz','known.flac',X'01','user','2026-01-01'),
                ('empty','Empty','Artist','','','Jazz','empty.flac',X'01','user','2026-01-01'),
                ('invalid','Invalid','Artist','','unknown','Jazz','invalid.flac',X'01','user','2026-01-01');",
        )
        .expect("create a legacy songs table");

    migrate(&db).expect("migrate legacy song years");

    let year_type: String = db
            .query_row(
                "SELECT data_type FROM information_schema.columns WHERE table_name = 'songs' AND column_name = 'year'",
                [],
                |row| row.get(0),
            )
            .expect("read migrated year type");
    assert_eq!(year_type, "SMALLINT");
    let known_year: i16 = db
        .query_row("SELECT year FROM songs WHERE id = 'known'", [], |row| {
            row.get(0)
        })
        .expect("read converted year");
    assert_eq!(known_year, 1959);
    for id in ["empty", "invalid"] {
        let year: Option<i16> = db
            .query_row("SELECT year FROM songs WHERE id = ?", [id], |row| {
                row.get(0)
            })
            .expect("read missing or invalid year");
        assert_eq!(year, None, "{id} year should become unknown");
    }
}

#[test]
fn migration_handles_legacy_songs_with_existing_search_index() {
    let db = Connection::open_in_memory().expect("open legacy in-memory DuckDB");
    db.execute_batch(
        "CREATE TABLE songs (
            id VARCHAR PRIMARY KEY,
            title VARCHAR NOT NULL,
            artist VARCHAR NOT NULL,
            album VARCHAR NOT NULL,
            year VARCHAR NOT NULL,
            genre VARCHAR NOT NULL,
            filename VARCHAR NOT NULL,
            audio BLOB NOT NULL,
            uploaded_by VARCHAR NOT NULL,
            uploaded_at VARCHAR NOT NULL
        );
        INSERT INTO songs VALUES ('known','Known','Artist','','1959','Jazz','known.flac',X'01','user','2026-01-01');
        CREATE INDEX songs_search_idx ON songs (artist, title);",
    )
    .expect("create a legacy songs table with an existing search index");

    migrate(&db).expect("migrate legacy songs with an existing search index");

    let year_type: String = db
        .query_row(
            "SELECT data_type FROM information_schema.columns WHERE table_name = 'songs' AND column_name = 'year'",
            [],
            |row| row.get(0),
        )
        .expect("read migrated year type");
    assert_eq!(year_type, "SMALLINT");

    let status_column: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'songs' AND column_name = 'status'",
            [],
            |row| row.get(0),
        )
        .expect("look up migrated status column");
    assert_eq!(status_column, 1);

    let search_index: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM duckdb_indexes() WHERE index_name = 'songs_search_idx'",
            [],
            |row| row.get(0),
        )
        .expect("look up recreated search index");
    assert_eq!(search_index, 1);
}
