use anyhow::{Context, Result, anyhow};
use duckdb::Connection;
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard, OnceLock},
};
use uuid::Uuid;

use super::{migrations::migrate, users::seed_admin};

pub struct LazyDatabase {
    path: String,
    reset_db: bool,
    admin_username: Option<String>,
    connection: OnceLock<Mutex<Connection>>,
    /// Serializes the one-time open so concurrent first requests share a
    /// single attempt instead of racing on the database file.
    opening: Mutex<()>,
}

impl LazyDatabase {
    pub fn new(path: String, reset_db: bool, admin_username: Option<String>) -> Self {
        Self {
            path,
            reset_db,
            admin_username,
            connection: OnceLock::new(),
            opening: Mutex::new(()),
        }
    }

    /// Opens and migrates the database unless it is already open.
    pub fn open(&self) -> Result<()> {
        if self.connection.get().is_some() {
            return Ok(());
        }
        let _opening = self
            .opening
            .lock()
            .map_err(|error| anyhow!("database open lock poisoned: {error}"))?;
        if self.connection.get().is_some() {
            return Ok(());
        }
        match open_database(&self.path, self.reset_db, self.admin_username.as_deref()) {
            Ok(connection) => {
                log::info!("Opened DuckDB at {}", self.path);
                let _ = self.connection.set(Mutex::new(connection));
                Ok(())
            }
            Err(error) => {
                let details = format!("{error:#}");
                if is_lock_conflict(&details) {
                    log::warn!(
                        "DuckDB at {} is locked by another instance ({details}); retrying on the next request",
                        self.path
                    );
                    return Err(anyhow!(
                        "DuckDB at {} is locked by another running instance; stop that instance or point DB_PATH at a different file",
                        self.path
                    ));
                }
                log::error!("Could not open DuckDB at {}: {details}", self.path);
                Err(error)
            }
        }
    }

    /// The shared connection, opening the database on first use.
    pub fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.open()?;
        self.connection
            .get()
            .expect("connection initialized above")
            .lock()
            .map_err(|error| anyhow!("database mutex poisoned: {error}"))
    }
}

/// Opens `DuckDB` at `path`, migrating the schema and applying `RESET_DB`.
///
/// Only called from [`LazyDatabase::open`], so the schema changes run exactly
/// once per process. A lock conflict is reported to the caller instead of being
/// waited out: the HTTP server is already listening, so the next request can
/// succeed once the other instance has released the file.
pub fn open_database(
    path: &str,
    reset_db: bool,
    admin_username: Option<&str>,
) -> Result<Connection> {
    if reset_db && std::path::Path::new(path).exists() {
        std::fs::remove_file(path).with_context(|| format!("removing database at {path}"))?;
    }
    let connection = open_with_wal_recovery(path)?;
    migrate(&connection)?;
    if reset_db {
        let username = admin_username.unwrap_or("admin");
        seed_admin(&connection, username)?;
        log::info!("Seeded admin account; log in with username '{username}' and password 'admin'");
    }
    Ok(connection)
}

/// Opens the database, quarantining the WAL and retrying once only for the
/// known `DuckDB` WAL-replay assertion. The database and WAL are copied first so
/// the original files remain available if recovery loses data or fails.
fn open_with_wal_recovery(path: &str) -> Result<Connection> {
    match Connection::open(path) {
        Ok(connection) => Ok(connection),
        Err(error) if is_wal_replay_failure(&error.to_string()) => {
            let backups = preserve_database_and_quarantine_wal(path)?;
            log::warn!(
                "DuckDB WAL replay assertion at {path}; quarantined the WAL and will retry once. Preserved database backup at {} and WAL backup at {}",
                backups.database.display(),
                backups.wal.display()
            );
            match Connection::open(path) {
                Ok(connection) => {
                    log::warn!(
                        "Opened DuckDB at {path} after bypassing its WAL; transactions present only in that WAL were not recovered"
                    );
                    Ok(connection)
                }
                Err(retry_error) => Err(anyhow!(
                    "opening DuckDB at {path} still failed after the one-time WAL recovery retry: {retry_error}; original files were preserved at {} and {}",
                    backups.database.display(),
                    backups.wal.display()
                )),
            }
        }
        Err(error) => Err(error).with_context(|| format!("opening DuckDB at {path}")),
    }
}

struct RecoveryBackups {
    database: PathBuf,
    wal: PathBuf,
}

/// Copies the database, then renames its WAL out of `DuckDB`'s expected sidecar
/// location. This only runs after the specific WAL-replay assertion.
fn preserve_database_and_quarantine_wal(path: &str) -> Result<RecoveryBackups> {
    let wal_path = PathBuf::from(format!("{path}.wal"));
    if !wal_path.exists() {
        return Err(anyhow!(
            "DuckDB reported a WAL replay failure at {path}, but the WAL sidecar {} no longer exists",
            wal_path.display()
        ));
    }

    let recovery_id = Uuid::new_v4();
    let database_backup = PathBuf::from(format!("{path}.recovery-{recovery_id}.bak"));
    let wal_backup = PathBuf::from(format!("{path}.wal.recovery-{recovery_id}.bak"));

    std::fs::copy(path, &database_backup).with_context(|| {
        format!(
            "preserving DuckDB at {path} before WAL recovery in {}",
            database_backup.display()
        )
    })?;
    std::fs::rename(&wal_path, &wal_backup).with_context(|| {
        format!(
            "quarantining DuckDB WAL {} as {}",
            wal_path.display(),
            wal_backup.display()
        )
    })?;

    Ok(RecoveryBackups {
        database: database_backup,
        wal: wal_backup,
    })
}

/// Matches only the reported WAL-replay assertion, not arbitrary open errors.
fn is_wal_replay_failure(message: &str) -> bool {
    message.contains("Failure while replaying WAL file")
        && message
            .contains("Calling DatabaseManager::GetDefaultDatabase with no default database set")
}

/// Whether a `DuckDB` error message describes a file held by another process.
pub fn is_lock_conflict(message: &str) -> bool {
    message.contains("Could not set lock") || message.contains("Conflicting lock")
}

#[cfg(test)]
mod tests {
    use super::{is_wal_replay_failure, preserve_database_and_quarantine_wal};
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn wal_recovery_only_matches_the_known_replay_assertion() {
        assert!(is_wal_replay_failure(
            "INTERNAL Error: Failure while replaying WAL file \"/storage/phemius.duckdb.wal\": Calling DatabaseManager::GetDefaultDatabase with no default database set"
        ));
        assert!(!is_wal_replay_failure(
            "IO Error: Could not set lock on file \"phemius.duckdb\": Conflicting lock is held"
        ));
        assert!(!is_wal_replay_failure(
            "INTERNAL Error: Failure while replaying WAL file: another error"
        ));
    }

    #[test]
    fn quarantining_a_wal_keeps_backups_of_both_files() {
        let directory = std::env::temp_dir().join(format!("phemius-recovery-{}", Uuid::new_v4()));
        fs::create_dir(&directory).expect("create test directory");
        let database = directory.join("library.duckdb");
        let wal = directory.join("library.duckdb.wal");
        fs::write(&database, b"database bytes").expect("write test database");
        fs::write(&wal, b"wal bytes").expect("write test WAL");

        let backups = preserve_database_and_quarantine_wal(
            database.to_str().expect("database path is UTF-8"),
        )
        .expect("preserve and quarantine files");

        assert_eq!(
            fs::read(&database).expect("read database"),
            b"database bytes"
        );
        assert!(!wal.exists(), "the bad WAL should be moved out of the way");
        assert_eq!(
            fs::read(backups.database).expect("read database backup"),
            b"database bytes"
        );
        assert_eq!(
            fs::read(backups.wal).expect("read WAL backup"),
            b"wal bytes"
        );

        fs::remove_dir_all(directory).expect("remove test directory");
    }
}
