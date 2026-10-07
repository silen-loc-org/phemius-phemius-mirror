use super::{
    active_user,
    forms::{GuestInviteForm, GuestTokenForm},
    is_admin, password_hash,
};
use crate::{
    config::APP_VERSION,
    state::{AppState, database},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{Error, HttpMessage, HttpRequest, HttpResponse, http::header, web};
use duckdb::{Connection, OptionalExt, params};
use maud::{PreEscaped, html};
use qrcode::{QrCode, render::svg};
use rand::RngCore;
use rand::rngs::OsRng;
use uuid::Uuid;

pub async fn create_guest_invite(
    form: web::Form<GuestInviteForm>,
    state: web::Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if !is_admin(&state, identity.as_ref())? {
        return Ok(if active_user(&state, identity.as_ref())?.is_some() {
            HttpResponse::Forbidden().body("Only the configured admin can invite guests.")
        } else {
            HttpResponse::SeeOther()
                .insert_header((header::LOCATION, "/auth/login"))
                .finish()
        });
    }
    if !(1..=720).contains(&form.duration_hours) {
        return Ok(HttpResponse::BadRequest().body("Guest access must last 1–720 hours."));
    }

    let now = chrono::Utc::now();
    let expires_at = now + chrono::Duration::hours(form.duration_hours);
    let token = Uuid::new_v4().simple().to_string();
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    db.execute(
        "INSERT INTO guest_invites (token,created_at,expires_at) VALUES (?,?,?)",
        params![token, now.to_rfc3339(), expires_at.to_rfc3339()],
    )
    .map_err(actix_web::error::ErrorInternalServerError)?;

    let connection_info = req.connection_info();
    let link = format!(
        "{}://{}/auth/guest#{token}",
        connection_info.scheme(),
        connection_info.host()
    );
    let qr = QrCode::new(link.as_bytes()).map_err(actix_web::error::ErrorInternalServerError)?;
    let qr_svg = qr.render::<svg::Color>().min_dimensions(240, 240).build();
    let body = html! {
        section class="card card-border guest-qr-card" {
            div class="card-body gap-4" {
                p class="eyebrow" { "GUEST INVITE READY" }
                h1 class="card-title" { "Scan to join" }
                p class="opacity-70" { "Each scan creates a separate temporary account and session. Anyone with this code can join until access expires." }
                div class="guest-qr" role="img" aria-label="QR code for guest sign-in" { (PreEscaped(qr_svg)) }
                dl class="guest-details" {
                    div { dt { "Access ends" } dd { (expires_at.format("%Y-%m-%d %H:%M UTC")) } }
                }
                details class="guest-link-details" {
                    summary class="link" { "Show sign-in link" }
                    p class="guest-link" { a href=(link) { (link) } }
                }
                a class="btn btn-outline" href="/auth/invites" { "Create another invite" }
            }
        }
    };
    Ok(layout("Guest invite", &body, true, true, true))
}

/// Serves the QR landing page; its token is carried in the URL fragment so it
/// is not sent in the request or written to the access log.
pub async fn guest_login_page() -> HttpResponse {
    let body = html! {
        section class="card card-border max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "GUEST INVITE" }
                h1 class="card-title" { "Joining the library…" }
                p id="guest-login-status" class="opacity-70" role="status" { "Creating your temporary guest account." }
                a class="btn btn-outline" href="/auth/login" { "Log in another way" }
                script src=(format!("/assets/guest-invite.js?v={APP_VERSION}")) defer {};
            }
        }
    };
    let mut response = layout("Guest sign-in", &body, false, false, false);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
    response
}

/// Uses a guest pass to create a fresh account and authenticated session.
pub async fn guest_claim(
    form: web::Form<GuestTokenForm>,
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let tx = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let expires_at = tx
        .query_row(
            "SELECT expires_at FROM guest_invites WHERE token = ? AND expires_at::TIMESTAMPTZ > current_timestamp",
            [form.token.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let Some(expires_at) = expires_at else {
        return Ok(HttpResponse::Gone().finish());
    };

    let user_id = create_guest_account(&tx, &expires_at, state.config.admin_username.as_deref())
        .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;

    Identity::login(&req.extensions(), user_id)
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::NoContent().finish())
}

fn create_guest_account(
    db: &Connection,
    expires_at: &str,
    admin_username: Option<&str>,
) -> anyhow::Result<String> {
    let username = loop {
        let candidate = random_guest_name();
        let already_used: i64 = db.query_row(
            "SELECT COUNT(*) FROM users WHERE username = ?",
            [&candidate],
            |row| row.get(0),
        )?;
        if already_used == 0 && admin_username != Some(candidate.as_str()) {
            break candidate;
        }
    };
    let user_id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let password_hash = password_hash(&Uuid::new_v4().to_string())?;
    db.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at,expires_at) VALUES (?,?,NULL,?,?,?)",
        params![user_id, username, password_hash, now.to_rfc3339(), expires_at],
    )?;
    Ok(user_id)
}

fn random_guest_name() -> String {
    const COLORS: &[&str] = &[
        "amber", "blue", "bright", "calm", "cedar", "coral", "cosmic", "crimson", "daring",
        "golden", "indigo", "jade", "lucky", "mellow", "silver", "violet",
    ];
    const ANIMALS: &[&str] = &[
        "badger", "cat", "crane", "dolphin", "falcon", "fox", "gecko", "heron", "koala", "lemur",
        "otter", "panda", "raven", "tiger", "whale", "wren",
    ];
    let mut random = [0_u8; 8];
    OsRng.fill_bytes(&mut random);
    let suffix = u32::from_be_bytes([random[4], random[5], random[6], random[7]]);
    format!(
        "guest-{}-{}-{suffix:08x}",
        COLORS[usize::from(random[0]) % COLORS.len()],
        ANIMALS[usize::from(random[1]) % ANIMALS.len()],
    )
}

#[cfg(test)]
mod tests {
    use super::create_guest_account;
    use crate::db::open_database;

    #[test]
    fn one_guest_pass_creates_distinct_accounts_for_multiple_claims() {
        let mut db = open_database(":memory:", false, None).expect("open in-memory database");
        let expires_at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        db.execute(
            "INSERT INTO guest_invites (token,created_at,expires_at) VALUES (?,?,?)",
            duckdb::params!["shared-pass", chrono::Utc::now().to_rfc3339(), expires_at],
        )
        .expect("create guest pass");

        let mut user_ids = Vec::new();
        for _ in 0..2 {
            let tx = db.transaction().expect("start guest claim transaction");
            let user_id = create_guest_account(&tx, &expires_at, None)
                .expect("create an account from the shared pass");
            tx.commit().expect("commit guest account");
            user_ids.push(user_id);
        }

        assert_ne!(user_ids[0], user_ids[1]);
        let guest_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM users WHERE expires_at = ?",
                [&expires_at],
                |row| row.get(0),
            )
            .expect("count accounts created for the pass");
        assert_eq!(guest_count, 2);
    }
}
