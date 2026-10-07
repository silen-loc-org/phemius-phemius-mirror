use anyhow::{Context, Result, anyhow};
use duckdb::Connection;
use std::sync::{Mutex, MutexGuard, OnceLock};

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
    let connection = Connection::open(path).with_context(|| format!("opening DuckDB at {path}"))?;
    migrate(&connection)?;
    if reset_db {
        let username = admin_username.unwrap_or("admin");
        seed_admin(&connection, username)?;
        log::info!("Seeded admin account; log in with username '{username}' and password 'admin'");
    }
    Ok(connection)
}

/// Whether a `DuckDB` error message describes a file held by another process.
pub fn is_lock_conflict(message: &str) -> bool {
    message.contains("Could not set lock") || message.contains("Conflicting lock")
}
