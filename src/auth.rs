use crate::{
    state::{AppState, database},
    views::{layout, layout_markup},
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpMessage, HttpRequest, HttpResponse,
    http::{StatusCode, header},
    web,
};
use anyhow::{Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use duckdb::params;
use maud::{Markup, html};
use rand::rngs::OsRng;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
}

#[derive(Deserialize)]
pub struct SignupForm {
    username: String,
    email: String,
    password: String,
    #[serde(default)]
    invite: String,
}

#[derive(Deserialize)]
pub struct SignupQuery {
    invite: Option<String>,
}

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    invite_secret: String,
}

#[derive(Deserialize)]
pub struct ResetPasswordForm {
    password: String,
}

/// The logged-in user's id, if the session carries a valid identity.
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
            "SELECT COUNT(*) FROM users WHERE id = ?",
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

pub fn password_hash(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| anyhow!(error.to_string()))?
        .to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Whether account setup and invite-based signup are enabled.
pub fn invites_enabled(state: &AppState) -> bool {
    state.config.admin_username.is_some() || state.config.invite_secret.is_some()
}

pub async fn login_page(state: web::Data<AppState>) -> HttpResponse {
    let body = html! {
        section class="login-panel" {
            div class="login-intro" {
                p class="eyebrow" { "WELCOME BACK" }
                h1 { "Welcome back." }
                p { "Sign in to continue to Phemius." }
            }
            (login_form())
            @if invites_enabled(&state) {
                p class="login-footnote" { "Need an account? " a class="link" href="/auth/signup" { "Sign up with an invitation" } }
            }
            @if state.config.invite_secret.is_some() {
                p class="login-footnote" { "Locked out of the admin account? " a class="link" href="/auth/invites" { "Create a rescue invite" } }
            }
        }
    };
    layout("Log in", body, false)
}

fn login_form() -> Markup {
    html! {
        form class="stack-form" method="post" action="/auth/login" {
            div class="field" { label for="username" { "Username" } input class="input" id="username" name="username" required autofocus; }
            div class="field" { label for="password" { "Password" } input class="input" id="password" name="password" type="password" required; }
            div class="form-actions" { button class="btn btn-primary" type="submit" { "Log in" } }
        }
    }
}

fn login_form_error(message: &str, signup_enabled: bool) -> Markup {
    html! {
        section class="login-panel" {
            div class="login-intro" {
                p class="eyebrow" { "WELCOME BACK" }
                h1 { "Welcome back." }
                p { "Sign in to continue to Phemius." }
            }
            div class="alert alert-error" role="alert" {
                p { (message) }
            }
            (login_form())
            @if signup_enabled {
                p class="login-footnote" { a class="link" href="/auth/signup" { "Sign up with an invitation" } }
            }
        }
    }
}

pub async fn login(
    form: web::Form<LoginForm>,
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    let found = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT id,password_hash FROM users WHERE username = ?",
            [&form.username],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .ok()
    };
    if let Some((id, _hash)) = found.filter(|(_, hash)| verify_password(&form.password, hash)) {
        Identity::login(&req.extensions(), id)
            .map_err(actix_web::error::ErrorInternalServerError)?;
        let destination = if state.config.admin_username.as_deref() == Some(&form.username) {
            "/auth/invites"
        } else {
            "/"
        };
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, destination))
            .finish());
    }
    Ok(HttpResponse::build(StatusCode::UNAUTHORIZED)
        .content_type("text/html; charset=utf-8")
        .body(
            layout_markup(
                "Log in",
                &login_form_error(
                    "That username and password didn’t match.",
                    invites_enabled(&state),
                ),
                false,
            )
            .into_string(),
        ))
}

pub async fn signup_page(
    state: web::Data<AppState>,
    query: web::Query<SignupQuery>,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let user_count: i64 = db
        .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let first_admin = user_count == 0;
    let signup_form_action = if first_admin {
        "/auth/signup".to_string()
    } else {
        format!(
            "/auth/signup{}",
            query
                .invite
                .as_deref()
                .map(|invite| format!("?invite={invite}"))
                .unwrap_or_default()
        )
    };
    let configured_admin = state.config.admin_username.as_deref().unwrap_or_default();
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "JOIN THE COLLECTION" }
                h1 class="card-title" { @if first_admin { "Set up the admin account" } @else { "Create your account" } }
                @if first_admin {
                    p class="opacity-70" { "This instance has no accounts yet. Create the configured admin account to get started." }
                } @else {
                    p class="opacity-70" { "An invitation from an admin is needed to join this private library." }
                }
                form class="stack-form" method="post" action=(signup_form_action) {
                    @if first_admin {
                        div class="field" { label for="username" { "Admin username" } input class="input" id="username" name="username" value=(configured_admin) readonly required; }
                    } @else {
                        div class="field" { label for="invite" { "Invitation code" } input class="input" id="invite" name="invite" value=(query.invite.as_deref().unwrap_or("")) required; }
                        div class="field" { label for="username" { "Username" } input class="input" id="username" name="username" minlength="3" maxlength="32" required; }
                    }
                    div class="field" { label for="email" { "Email (optional)" } input class="input" id="email" name="email" type="email"; }
                    div class="field" { label for="password" { "Password" } input class="input" id="password" name="password" type="password" minlength="8" required; }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Create account" } }
                }
            }
        }
    };
    Ok(layout("Create account", body, false))
}

pub async fn signup(
    form: web::Form<SignupForm>,
    query: web::Query<SignupQuery>,
    state: web::Data<AppState>,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    if form.username.trim().len() < 3 || form.username.trim().len() > 32 || form.password.len() < 8
    {
        return Ok(HttpResponse::BadRequest()
            .body("Username must be 3–32 characters and password at least 8 characters."));
    }
    let invite = if form.invite.trim().is_empty() {
        query.invite.as_deref().unwrap_or_default()
    } else {
        form.invite.trim()
    };
    let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let tx = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let user_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let is_first_admin = user_count == 0
        && state
            .config
            .admin_username
            .as_deref()
            .is_some_and(|admin| admin == form.username.trim());
    let valid_invite = if is_first_admin {
        true
    } else {
        tx.query_row(
            "SELECT COUNT(*) FROM invites WHERE token = ? AND expires_at::TIMESTAMPTZ > current_timestamp",
            [invite],
            |row| row.get::<_, i64>(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?
            > 0
    };
    if !valid_invite {
        return Ok(HttpResponse::BadRequest()
            .body("That invitation is invalid, expired, or already used."));
    }
    let password_hash =
        password_hash(&form.password).map_err(actix_web::error::ErrorInternalServerError)?;
    let user_id = Uuid::new_v4().to_string();
    let email = form.email.trim();
    let email = (!email.is_empty()).then_some(email);
    if let Err(error) = tx.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at) VALUES (?,?,?,?,?)",
        params![
            user_id,
            form.username.trim(),
            email,
            password_hash,
            chrono::Utc::now().to_rfc3339()
        ],
    ) {
        log::debug!("Signup insert rejected: {error}");
        return Ok(HttpResponse::Conflict().body("That username is already taken."));
    }
    if !is_first_admin {
        tx.execute("DELETE FROM invites WHERE token = ?", [invite])
            .map_err(actix_web::error::ErrorInternalServerError)?;
    }
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/auth/login"))
        .finish())
}

pub async fn invite_page(
    state: web::Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    let is_admin = is_admin(&state, identity.as_ref())?;
    if !is_admin && state.config.invite_secret.is_none() {
        return Ok(if active_user(&state, identity.as_ref())?.is_some() {
            HttpResponse::Forbidden().body("Only the configured admin can create invitations.")
        } else {
            HttpResponse::SeeOther()
                .insert_header((header::LOCATION, "/auth/login"))
                .finish()
        });
    }
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { @if is_admin { "LIBRARY ADMIN" } @else { "ACCOUNT RECOVERY" } }
                h1 class="card-title" { "Create an invite" }
                @if is_admin {
                    p class="opacity-70" { "Generate a one-time signup link. It expires after 24 hours." }
                } @else {
                    p class="opacity-70" { "Enter the recovery invite secret configured for this instance to generate a one-time signup link." }
                }
                form class="stack-form" method="post" action="/auth/invites" {
                    @if !is_admin {
                        div class="field" { label for="invite_secret" { "Recovery invite secret" } input class="input" id="invite_secret" name="invite_secret" type="password" required; }
                    }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Generate invite link" } }
                }
            }
        }
    };
    Ok(layout("Create an invite", body, true))
}

pub async fn create_invite(
    form: web::Form<InviteForm>,
    state: web::Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    let is_admin = is_admin(&state, identity.as_ref())?;
    let secret_matches = state
        .config
        .invite_secret
        .as_deref()
        .is_some_and(|secret| secret == form.invite_secret);
    if !is_admin && !secret_matches {
        if state.config.invite_secret.is_some() {
            return Ok(HttpResponse::Unauthorized().body("Invalid recovery invite secret."));
        }
        return Ok(if active_user(&state, identity.as_ref())?.is_some() {
            HttpResponse::Forbidden().body("Only the configured admin can create invitations.")
        } else {
            HttpResponse::SeeOther()
                .insert_header((header::LOCATION, "/auth/login"))
                .finish()
        });
    }
    let token = Uuid::new_v4().to_string();
    let created_at = chrono::Utc::now();
    let expires_at = created_at + chrono::Duration::days(1);
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    db.execute(
        "INSERT INTO invites (token,created_at,expires_at) VALUES (?,?,?)",
        params![token, created_at.to_rfc3339(), expires_at.to_rfc3339()],
    )
    .map_err(actix_web::error::ErrorInternalServerError)?;
    let connection_info = req.connection_info();
    let link = format!(
        "{}://{}/auth/signup?invite={token}",
        connection_info.scheme(),
        connection_info.host()
    );
    log::info!("Generated invite link: {link}");
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "INVITE READY" }
                h1 class="card-title" { "Share the link" }
                p class="opacity-70" { "This link can be used once to create an account and expires in 24 hours." }
                p { a class="link link-primary" href=(link) { (link) } }
                a class="btn btn-outline" href="/auth/invites" { "Create another" }
            }
        }
    };
    Ok(layout("Invite created", body, true))
}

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
            "SELECT COUNT(*) FROM users WHERE id = ? AND username = ?",
            params![user_id, admin_username],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_hashed_and_verified() {
        let hash = password_hash("correct horse battery staple").expect("hash password");
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
    }

    #[test]
    fn hashes_are_salted_so_they_differ_per_call() {
        let first = password_hash("same password").expect("hash once");
        let second = password_hash("same password").expect("hash twice");
        assert_ne!(first, second);
        assert!(verify_password("same password", &first));
        assert!(verify_password("same password", &second));
    }
}
