use super::{active_user, current_user, forms::ResetPasswordForm, is_admin, password_hash};
use crate::state::{AppState, database};
use actix_identity::Identity;
use actix_web::{Error, HttpResponse, http::header, web};
use duckdb::params;

pub async fn reset_user_password(
    path: web::Path<String>,
    form: web::Form<ResetPasswordForm>,
    state: web::Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if !is_admin(&state, identity.as_ref())? {
        return Ok(if active_user(&state, identity.as_ref())?.is_some() {
            HttpResponse::Forbidden().body("Only the configured admin can manage users.")
        } else {
            HttpResponse::SeeOther()
                .insert_header((header::LOCATION, "/auth/login"))
                .finish()
        });
    }
    if form.password.len() < 8 || form.password.len() > 1024 {
        return Ok(HttpResponse::BadRequest().body("Password must be 8–1024 characters."));
    }
    let password_hash =
        password_hash(&form.password).map_err(actix_web::error::ErrorInternalServerError)?;
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let updated = db
        .execute(
            "UPDATE users SET password_hash = ? WHERE id = ?",
            params![password_hash, path.as_str()],
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if updated == 0 {
        return Ok(HttpResponse::NotFound().finish());
    }
    Ok(redirect_to_users("password-reset"))
}

pub async fn remove_user(
    path: web::Path<String>,
    state: web::Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if !is_admin(&state, identity.as_ref())? {
        return Ok(if active_user(&state, identity.as_ref())?.is_some() {
            HttpResponse::Forbidden().body("Only the configured admin can manage users.")
        } else {
            HttpResponse::SeeOther()
                .insert_header((header::LOCATION, "/auth/login"))
                .finish()
        });
    }
    let Some(admin_username) = state.config.admin_username.as_deref() else {
        return Ok(HttpResponse::Forbidden().finish());
    };
    let Some(admin_id) = current_user(identity.as_ref()) else {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    };
    if path.as_str() == admin_id {
        return Ok(
            HttpResponse::Conflict().body("You cannot remove the account you are signed in with.")
        );
    }

    let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let tx = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let target_exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM users WHERE id = ?",
            [path.as_str()],
            |row| row.get(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if target_exists == 0 {
        return Ok(HttpResponse::NotFound().finish());
    }
    let target_username: String = tx
        .query_row(
            "SELECT username FROM users WHERE id = ?",
            [path.as_str()],
            |row| row.get(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if target_username == admin_username {
        return Ok(HttpResponse::Conflict().body("The configured admin account cannot be removed."));
    }
    tx.execute(
        "DELETE FROM guest_invites WHERE user_id = ?",
        [path.as_str()],
    )
    .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.execute(
        "DELETE FROM ai_conversations WHERE user_id = ?",
        [path.as_str()],
    )
    .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.execute("DELETE FROM users WHERE id = ?", [path.as_str()])
        .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(redirect_to_users("user-removed"))
}

fn redirect_to_users(notice: &str) -> HttpResponse {
    HttpResponse::SeeOther()
        .insert_header((
            header::LOCATION,
            format!("/debug?tab=users&notice={notice}"),
        ))
        .finish()
}
