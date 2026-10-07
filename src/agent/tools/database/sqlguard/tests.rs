use super::*;

#[test]
fn queries_against_the_music_table_pass() {
    let allowed = [
        "SELECT title, artist FROM songs LIMIT 10",
        "select artist, count(*) as tracks from songs group by artist",
        "FROM songs SELECT title, album",
        "SELECT * FROM songs WHERE title ILIKE '%blue%'",
        "WITH recent AS (SELECT * FROM songs) SELECT count(*) FROM recent",
        "SELECT * EXCLUDE (genre) FROM songs",
        "SELECT genre, count(*) FROM songs GROUP BY ALL",
        "SELECT count(*) FILTER (WHERE genre = 'Jazz') FROM songs",
        "SELECT * FROM generate_series(1, 3)",
        "EXPLAIN SELECT * FROM songs",
        "EXPLAIN ANALYZE SELECT * FROM songs",
        "SELECT 1;",
    ];
    for sql in allowed {
        assert!(guard_read_only_sql(sql).is_ok(), "{sql} should be allowed");
    }
}

#[test]
fn only_one_statement_is_run_per_call() {
    for sql in [
        "SELECT 1; SELECT 2",
        "SELECT 1; DROP TABLE songs",
        "SELECT * FROM songs; DELETE FROM songs",
    ] {
        assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
    }
}

#[test]
fn statements_that_change_data_are_refused() {
    for sql in [
        "INSERT INTO songs (title) VALUES ('x')",
        "UPDATE songs SET genre = 'Jazz'",
        "DELETE FROM songs",
        "CREATE TABLE t (x INTEGER)",
        "DROP TABLE songs",
        "ALTER TABLE songs ADD COLUMN x VARCHAR",
        "TRUNCATE songs",
        "ATTACH 'other.duckdb' AS other",
        "COPY songs TO '/tmp/songs.csv'",
        "COPY (SELECT 1) TO '/tmp/x.parquet'",
        "SET threads = 4",
        "CALL pragma_version()",
        "PRAGMA database_list",
        "INSTALL httpfs",
        "LOAD httpfs",
        "DETACH other",
        "PREPARE p AS SELECT 1",
        "SELECT * FROM users",
        "SELECT song_id FROM _agent_song_base",
        "SELECT * FROM duckdb_tables()",
        "SHOW TABLES",
        "DESCRIBE songs",
    ] {
        assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
    }
}

#[test]
fn writes_hidden_in_subqueries_are_refused() {
    for sql in [
        "WITH wiped AS (DELETE FROM songs RETURNING title) SELECT * FROM wiped",
        "EXPLAIN ANALYZE DELETE FROM songs",
        "SELECT * FROM songs WHERE EXISTS (INSERT INTO songs (title) VALUES ('x'))",
    ] {
        assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
    }
    assert!(guard_read_only_sql("SELECT (SELECT count(*) FROM songs) AS total").is_ok());
}

#[test]
fn a_file_name_cannot_stand_in_for_a_table() {
    for sql in [
        "SELECT * FROM 'songs.csv'",
        "SELECT * FROM songs.csv",
        "SELECT * FROM \"/tmp/songs.duckdb\"",
        "SELECT * FROM read_csv_auto('songs.csv')",
    ] {
        assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
    }
}

#[test]
fn reading_files_and_writing_them_are_refused() {
    for sql in [
        "SELECT * FROM read_csv('/etc/passwd')",
        "SELECT * FROM read_parquet('songs.parquet')",
        "SELECT * FROM glob('**/*.csv')",
        "SELECT read_blob('/etc/hostname')",
        "SELECT read_text('/etc/hostname') AS host",
        "SELECT * FROM '/tmp/songs.csv'",
    ] {
        assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
    }
}

#[test]
fn empty_and_huge_queries_are_refused() {
    assert!(guard_read_only_sql("").is_err());
    assert!(guard_read_only_sql("   \n\t ").is_err());
    assert!(guard_read_only_sql("-- just a comment").is_err());
    assert!(guard_read_only_sql(&format!("SELECT '{}'", "x".repeat(MAX_SQL_LEN))).is_err());
}

#[test]
fn comments_and_strings_do_not_hide_a_second_statement() {
    assert!(guard_read_only_sql("SELECT ';' AS semicolon").is_ok());
    assert!(guard_read_only_sql("SELECT 'delete from songs' AS note").is_ok());
    assert!(guard_read_only_sql("-- SELECT 1\nSELECT 2").is_ok());
    assert!(guard_read_only_sql("SELECT 'unterminated ; DROP TABLE songs").is_err());
}

#[test]
fn the_guarded_sql_is_what_will_run() {
    let guarded = guard_read_only_sql("select title /* the song */ from songs")
        .expect("comment stripped from the statement");
    assert!(!guarded.contains("the song"), "{guarded}");
    assert!(guarded.to_lowercase().contains("from songs"), "{guarded}");
}
