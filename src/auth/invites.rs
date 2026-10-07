use super::{active_user, forms::InviteForm, invites_enabled, is_admin, is_guest};
use crate::state::{AppState, database};
use crate::views::layout;
use actix_identity::Identity;
use actix_web::{Error, HttpRequest, HttpResponse, http::header, web};
use duckdb::params;
use maud::html;
use uuid::Uuid;

pub async fn invite_page(
    state: web::Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    let is_admin = is_admin(&state, identity.as_ref())?;
    let can_edit_songs = !is_guest(&state, identity.as_ref())?;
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
        div class="invite-page" {
            @if is_admin {
                section class="card card-border invite-card" {
                    div class="card-body gap-4" {
                        p class="eyebrow" { "GUEST ACCESS" }
                        h1 class="card-title" { "Invite a guest" }
                        p class="opacity-70" { "Create a reusable guest pass. Every scan creates a separate temporary account; access ends automatically after the duration you choose." }
                        form class="stack-form" method="post" action="/auth/guests" {
                            div class="field" {
                                label class="label" for="duration_hours" { "Access duration (hours)" }
                                input class="input" id="duration_hours" name="duration_hours" type="number" min="1" max="720" value="4" required;
                                p class="field-help" { "Choose between 1 hour and 30 days." }
                            }
                            div class="form-actions" { button class="btn btn-primary" type="submit" { "Show QR code" } }
                        }
                    }
                }
            }
            section class="card card-border invite-card" {
                div class="card-body gap-4" {
                    p class="eyebrow" { @if is_admin { "ACCOUNT INVITATION" } @else { "ACCOUNT RECOVERY" } }
                    h2 class="card-title" { "Create an invite" }
                    @if is_admin {
                        p class="opacity-70" { "Generate a one-time signup link. It expires after 24 hours." }
                    } @else {
                        p class="opacity-70" { "Enter the recovery invite secret configured for this instance to generate a one-time signup link." }
                    }
                    form class="stack-form" method="post" action="/auth/invites" {
                        @if !is_admin {
                            div class="field" { label class="label" for="invite_secret" { "Recovery invite secret" } input class="input" id="invite_secret" name="invite_secret" type="password" required; }
                        }
                        div class="form-actions" { button class="btn btn-outline" type="submit" { "Generate signup link" } }
                    }
                }
            }
        }
    };
    Ok(layout(
        "Create an invite",
        &body,
        true,
        is_admin,
        can_edit_songs,
    ))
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
    let can_edit_songs = !is_guest(&state, identity.as_ref())?;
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
        section class="card card-border max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "INVITE READY" }
                h1 class="card-title" { "Share the link" }
                p class="opacity-70" { "This link can be used once to create an account and expires in 24 hours." }
                p { a class="link link-primary" href=(link) { (link) } }
                a class="btn btn-outline" href="/auth/invites" { "Create another" }
            }
        }
    };
    Ok(layout(
        "Invite created",
        &body,
        true,
        is_admin,
        can_edit_songs,
    ))
}
