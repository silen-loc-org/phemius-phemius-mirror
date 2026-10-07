use super::{
    forms::{SignupForm, SignupQuery},
    invites_enabled, password_hash,
};
use crate::{
    state::{AppState, database},
    views::layout,
};
use actix_web::{Error, HttpResponse, http::header, web};
use duckdb::params;
use maud::html;
use uuid::Uuid;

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
    let first_user = user_count == 0;
    let signup_form_action = format!(
        "/auth/signup{}",
        query
            .invite
            .as_deref()
            .map(|invite| format!("?invite={invite}"))
            .unwrap_or_default()
    );
    let body = html! {
        section class="card card-border max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "JOIN THE COLLECTION" }
                h1 class="card-title" { "Create your account" }
                @if first_user {
                    p class="opacity-70" { "This instance has no accounts yet. A valid invitation is required to create the first account." }
                } @else {
                    p class="opacity-70" { "An invitation from an admin is needed to join this private library." }
                }
                form class="stack-form" method="post" action=(signup_form_action) {
                    div class="field" { label class="label" for="username" { "Username" } input class="input" id="username" name="username" minlength="3" maxlength="32" autocomplete="username" required; }
                    div class="field" { label class="label" for="invite" { "Invitation code" } input class="input" id="invite" name="invite" value=(query.invite.as_deref().unwrap_or("")) required; }
                    div class="field" { label class="label" for="email" { "Email (optional)" } input class="input" id="email" name="email" type="email"; }
                    div class="field" { label class="label" for="password" { "Password" } input class="input" id="password" name="password" type="password" minlength="8" required; }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Create account" } }
                }
            }
        }
    };
    Ok(layout("Create account", &body, false, false, false))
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
    let valid_invite = tx
        .query_row(
            "SELECT COUNT(*) FROM invites WHERE token = ? AND expires_at::TIMESTAMPTZ > current_timestamp",
            [invite],
            |row| row.get::<_, i64>(0),
        )
        .map_err(actix_web::error::ErrorInternalServerError)?
        > 0;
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
    tx.execute("DELETE FROM invites WHERE token = ?", [invite])
        .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/auth/login"))
        .finish())
}
