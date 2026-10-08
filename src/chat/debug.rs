use crate::{
    auth::{active_user, is_admin},
    db::{self, StoredConversation, StoredUser},
    state::{AppState, database},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};
use maud::{Markup, html};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct PageQuery {
    page: Option<usize>,
    tab: Option<String>,
    notice: Option<String>,
}

pub async fn debug_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    };
    let admin = is_admin(&state, identity.as_ref())?;
    if !admin {
        return Ok(HttpResponse::Forbidden().finish());
    }
    let users_tab = query.tab.as_deref() == Some("users");
    let page = query.page.unwrap_or(1).max(1);
    let (conversations, has_more, users, song_storage_usage) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        if users_tab {
            (
                Vec::new(),
                false,
                db::stored_users(&db).map_err(actix_web::error::ErrorInternalServerError)?,
                None,
            )
        } else {
            let (conversations, has_more) = db::stored_conversations(&db, &user_id, page)
                .map_err(actix_web::error::ErrorInternalServerError)?;
            let song_storage_usage =
                db::song_storage_usage(&db).map_err(actix_web::error::ErrorInternalServerError)?;
            (
                conversations,
                has_more,
                Vec::new(),
                Some(song_storage_usage),
            )
        }
    };
    let body = html! {
        div class="page-head" {
            div class="page-title" {
                p class="eyebrow" { "DATABASE INSPECTOR" }
                h1 { @if users_tab { "Manage users" } @else { "AI conversations" } }
            }
        }
        @if admin {
            nav class="tabs tabs-border debug-tabs" role="tablist" aria-label="Debug sections" {
                a role="tab" aria-selected=(!users_tab) class=(if users_tab { "tab" } else { "tab tab-active" }) href="/admin" hx-get="/admin" hx-target="#admin-workspace" hx-swap="outerHTML" hx-push-url="true" { "Conversations" }
                a role="tab" aria-selected=(users_tab) class=(if users_tab { "tab tab-active" } else { "tab" }) href="/admin?tab=users" hx-get="/admin?tab=users" hx-target="#admin-workspace" hx-swap="outerHTML" hx-push-url="true" { "Users" }
            }
        }
        @if users_tab {
            p class="page-meta" { "Manage accounts on this instance. Removing an account also deletes its saved conversations." }
            a class="btn btn-primary invite-users-button" href="/auth/invites" { "Invite a guest" }
            @match query.notice.as_deref() {
                Some("password-reset") => div class="alert alert-success debug-notice" role="status" { "Password updated." },
                Some("user-removed") => div class="alert alert-success debug-notice" role="status" { "User and saved conversations removed." },
                _ => {},
            }
            div class="debug-table-wrap" {
                table class="table table-sm debug-table user-table" {
                    thead { tr { th { "Username" } th { "Email" } th { "Created" } th { "Access" } th { "Reset password" } th { "Account" } } }
                    tbody { (user_rows(&users, state.config.admin_username.as_deref(), &user_id)) }
                }
            }
        } @else {
            p class="page-meta" { "Your saved chat transcripts, newest activity first." }
            @if let Some(usage) = &song_storage_usage {
                (song_storage_stats(usage))
            }
            div class="debug-table-wrap" {
                table class="table table-sm debug-table" {
                    thead { tr { th { "Conversation" } th { "Messages" } th { "Created" } th { "Updated" } } }
                    tbody id="conversation-rows" {
                        (conversation_rows(&conversations, page, has_more))
                    }
                }
            }
        }
    };
    let workspace = crate::views::admin_workspace("debug", &body);
    let title = if users_tab {
        "Manage users"
    } else {
        "AI conversation debug"
    };
    if crate::views::is_htmx(&req) {
        return Ok(crate::views::fragment(title, workspace));
    }
    Ok(layout(title, &workspace, true, true))
}

fn song_storage_stats(usage: &db::SongStorageUsage) -> Markup {
    let audio_bytes = u128::try_from(usage.audio_bytes).unwrap_or_default();
    let metadata_bytes = u128::try_from(usage.metadata_bytes).unwrap_or_default();
    let total_bytes = audio_bytes.saturating_add(metadata_bytes);
    html! {
        div class="stats stats-vertical sm:stats-horizontal debug-song-storage" aria-label="Song storage" {
            div class="stat" {
                div class="stat-title" { "Audio" }
                div class="stat-value" { (format_bytes(audio_bytes, 1_000_000, 2)) " MB" }
                div class="stat-desc" { (format_bytes(audio_bytes, 1_000_000_000, 6)) " GB" }
            }
            div class="stat" {
                div class="stat-title" { "Track metadata" }
                div class="stat-value" { (format_bytes(metadata_bytes, 1_000_000, 2)) " MB" }
                div class="stat-desc" {
                    (format_bytes(metadata_bytes, 1_000_000_000, 6)) " GB · title, artist, album, year, genre"
                }
            }
            div class="stat" {
                div class="stat-title" { "Total" }
                div class="stat-value" { (format_bytes(total_bytes, 1_000_000, 2)) " MB" }
                div class="stat-desc" {
                    (format_bytes(total_bytes, 1_000_000_000, 6)) " GB · " (usage.song_count) " tracks"
                }
            }
        }
    }
}

/// Formats decimal storage units without a lossy integer-to-float conversion.
fn format_bytes(bytes: u128, divisor: u128, precision: u32) -> String {
    let scale = 10_u128.pow(precision);
    let rounded = bytes.saturating_mul(scale).saturating_add(divisor / 2) / divisor;
    let whole = rounded / scale;
    let fraction = rounded % scale;
    let width = usize::try_from(precision).unwrap_or_default();
    format!("{whole}.{fraction:0width$}")
}

/// The htmx fragment appended when the inspector scrolls into more rows.
pub async fn debug_conversations_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(HttpResponse::Unauthorized().finish());
    };
    if !is_admin(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().finish());
    }
    let page = query.page.unwrap_or(1).max(1);
    let (conversations, has_more) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::stored_conversations(&db, &user_id, page)
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(conversation_rows(&conversations, page, has_more).into_string()))
}

fn user_rows(users: &[StoredUser], admin_username: Option<&str>, current_user_id: &str) -> Markup {
    html! {
        @for user in users {
            tr {
                td class="user-name" { (user.username) }
                td { (user.email.as_deref().filter(|email| !email.is_empty()).unwrap_or("—")) }
                td { (user.created_at) }
                td {
                    @if let Some(expires_at) = user.expires_at.as_deref() {
                        span class="badge badge-warning user-expiry" { "Guest · " (expires_at) }
                    } @else {
                        span class="badge badge-neutral" { "Permanent" }
                    }
                }
                td {
                    form class="user-password-form" method="post" action=(format!("/debug/users/{}/password", user.id)) {
                        input class="input input-sm" type="password" name="password" placeholder="New password" minlength="8" maxlength="1024" autocomplete="new-password" aria-label=(format!("New password for {}", user.username)) required;
                        button class="btn btn-outline btn-sm" type="submit" { "Reset" }
                    }
                }
                td {
                    @if admin_username != Some(user.username.as_str()) && user.id != current_user_id {
                        form method="post" action=(format!("/debug/users/{}/delete", user.id)) onsubmit="return confirm('Remove this user and their saved conversations?');" {
                            button class="btn btn-error btn-sm" type="submit" { "Remove" }
                        }
                    } @else {
                        span class="badge badge-neutral user-protected" { "Admin" }
                    }
                }
            }
        }
        @if users.is_empty() {
            tr class="debug-empty" { td colspan="6" { "No accounts were found." } }
        }
    }
}

fn conversation_rows(conversations: &[StoredConversation], page: usize, has_more: bool) -> Markup {
    html! {
        @for conversation in conversations {
            tr {
                td class="debug-id" { (conversation.id) }
                td {
                    @let messages = serde_json::from_str::<serde_json::Value>(&conversation.messages)
                        .and_then(|value| serde_json::to_string_pretty(&value))
                        .unwrap_or_else(|_| conversation.messages.clone());
                    details class="collapse debug-transcript" {
                        summary class="collapse-title" { "View transcript" }
                        div class="collapse-content" {
                            pre class="debug-json" { (messages) }
                        }
                    }
                }
                td { (conversation.created_at) }
                td { (conversation.updated_at) }
            }
        }
        @if conversations.is_empty() && page == 1 {
            tr class="debug-empty" { td colspan="4" { "No conversations have been saved yet." } }
        }
        @if has_more {
            tr hx-get=(format!("/debug/conversations?page={}", page + 1)) hx-swap="outerHTML" hx-trigger="revealed" {
                td colspan="4" class="debug-loading" {
                    span class="loading loading-spinner loading-xs" aria-hidden="true" {}
                    " Loading more conversations…"
                }
            }
        }
    }
}
