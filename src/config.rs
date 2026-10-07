use actix_web::cookie::Key;
use anyhow::{Result, anyhow};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub const SESSION_COOKIE_NAME: &str = "phemius_session";
pub const DEFAULT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Config {
    pub port: u16,
    pub db_path: String,
    pub agent_cache_path: String,
    pub reset_db: bool,
    pub admin_username: Option<String>,
    pub invite_secret: Option<String>,
    pub inference_api: String,
    pub inference_api_key: Option<String>,
    pub inference_model: String,
    pub session_key: Key,
    pub cache_control: String,
}

/// Reads the process configuration from the environment.
///
/// Every setting has a usable default so the app can start with nothing
/// configured; only a malformed `SESSION_SECRET` is fatal, and that is
/// reported by [`Result`] for the caller to turn into a startup failure.
pub fn from_env() -> Result<Config> {
    let db_path = env::var("DB_PATH").unwrap_or_else(|_| "phemius.duckdb".to_string());
    let agent_cache_path = env::var("AGENT_CACHE_PATH")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| format!("{db_path}.agent-cache.duckdb"));
    if paths_refer_to_same_file(&db_path, &agent_cache_path) {
        return Err(anyhow!("AGENT_CACHE_PATH must be different from DB_PATH"));
    }
    let reset_db = env::var("RESET_DB").is_ok_and(|value| value == "true");
    let admin_username = env::var("ADMIN_USERNAME")
        .ok()
        .map(|username| username.trim().to_string())
        .filter(|username| !username.is_empty());
    if admin_username
        .as_ref()
        .is_some_and(|username| username.len() < 3 || username.len() > 32)
    {
        return Err(anyhow!("ADMIN_USERNAME must be 3–32 characters"));
    }
    let session_key = if let Ok(secret) = env::var("SESSION_SECRET") {
        Key::try_from(secret.as_bytes())
            .map_err(|_| anyhow!("SESSION_SECRET must contain at least 64 bytes"))?
    } else {
        log::warn!("SESSION_SECRET is unset; sessions will be invalidated when the app restarts");
        Key::generate()
    };
    Ok(Config {
        port: env::var("PORT")
            .ok()
            .and_then(|port| port.parse().ok())
            .unwrap_or(8080),
        db_path,
        agent_cache_path,
        reset_db,
        admin_username,
        invite_secret: env::var("INVITE_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty()),
        inference_api: env::var("INFERENCE_API")
            .unwrap_or_else(|_| "https://opencode.ai/inference".to_string())
            .trim_end_matches('/')
            .to_string(),
        inference_api_key: env::var("GO_AI_API_KEY")
            .or_else(|_| env::var("INFERENCE_API_KEY"))
            .ok()
            .filter(|key| !key.trim().is_empty()),
        inference_model: env::var("INFERENCE_MODEL").unwrap_or_else(|_| "gpt-5-nano".to_string()),
        session_key,
        cache_control: env::var("CACHE_CONTROL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CACHE_CONTROL.to_string()),
    })
}

fn paths_refer_to_same_file(first: &str, second: &str) -> bool {
    if first == second {
        return true;
    }
    let first = resolved_path(first);
    let second = resolved_path(second);
    first == second
}

fn resolved_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| {
        if parent.is_absolute() {
            parent.to_path_buf()
        } else {
            env::current_dir().unwrap_or_default().join(parent)
        }
    });
    parent.join(path.file_name().unwrap_or_default())
}
