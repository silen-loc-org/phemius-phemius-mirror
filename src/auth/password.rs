use super::{forms::LoginForm, invites_enabled};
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
use maud::{Markup, html};
use rand::rngs::OsRng;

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
pub async fn login_page(state: web::Data<AppState>) -> HttpResponse {
    let body = html! {
        section class="card card-border login-panel" {
            div class="card-body" {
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
        }
    };
    layout("Log in", &body, false, false, false)
}

fn login_form() -> Markup {
    html! {
        form class="stack-form" method="post" action="/auth/login" {
            div class="field" { label class="label" for="username" { "Username" } input class="input" id="username" name="username" required autofocus; }
            div class="field" { label class="label" for="password" { "Password" } input class="input" id="password" name="password" type="password" required; }
            div class="form-actions" { button class="btn btn-primary" type="submit" { "Log in" } }
        }
    }
}

fn login_form_error(message: &str, signup_enabled: bool) -> Markup {
    html! {
        section class="card card-border login-panel" {
            div class="card-body" {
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
}

pub async fn login(
    form: web::Form<LoginForm>,
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    let found = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT id,password_hash FROM users WHERE username = ? AND (expires_at IS NULL OR expires_at::TIMESTAMPTZ > current_timestamp)",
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
                false,
                false,
            )
            .into_string(),
        ))
}
