use crate::state::{AppState, database};
use actix_identity::Identity;
use actix_web::{Error, HttpResponse, http::header, web};
use duckdb::params;

pub fn current_user(identity: Option<&Identity>) -> Option<String> {
    identity?.id().ok()
}

/// Returns the signed-in user only while its account still exists.
///
/// This makes account removal revoke access for existing identity cookies on
/// their next authenticated request instead of leaving a deleted account usable.
pub fn active_user(
    state: &web::Data<AppState>,
    identity: Option<&Identity>,
) -> Result<Option<String>, Error> {
    let Some(user_id) = current_user(identity) else {
        return Ok(None);
    };
    let db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    let exists: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM users WHERE id = ? AND (expires_at IS NULL OR expires_at::TIMESTAMPTZ > current_timestamp)",
            [&user_id],
            |row| row.get(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if exists > 0 {
        Ok(Some(user_id))
    } else {
        Ok(None)
    }
}
pub fn is_admin(state: &web::Data<AppState>, identity: Option<&Identity>) -> Result<bool, Error> {
    let (Some(admin_username), Some(user_id)) = (
        state.config.admin_username.as_deref(),
        current_user(identity),
    ) else {
        return Ok(false);
    };
    let db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM users WHERE id = ? AND username = ? AND (expires_at IS NULL OR expires_at::TIMESTAMPTZ > current_timestamp)",
            params![user_id, admin_username],
            |row| row.get(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(count > 0)
}

/// Returns whether the signed-in account is a temporary guest account.
pub fn is_guest(state: &web::Data<AppState>, identity: Option<&Identity>) -> Result<bool, Error> {
    let Some(user_id) = current_user(identity) else {
        return Ok(false);
    };
    let db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM users WHERE id = ? AND expires_at IS NOT NULL AND expires_at::TIMESTAMPTZ > current_timestamp",
            [&user_id],
            |row| row.get(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(count > 0)
}

pub async fn logout(identity: Identity) -> HttpResponse {
    identity.logout();
    HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/"))
        .finish()
}
