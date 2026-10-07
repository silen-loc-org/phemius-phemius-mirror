#[derive(Deserialize)]
pub struct LoginForm {
    pub(super) username: String,
    pub(super) password: String,
}

#[derive(Deserialize)]
pub struct SignupForm {
    pub(super) username: String,
    pub(super) email: String,
    pub(super) password: String,
    #[serde(default)]
    pub(super) invite: String,
}

#[derive(Deserialize)]
pub struct SignupQuery {
    pub(super) invite: Option<String>,
}

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    pub(super) invite_secret: String,
}

#[derive(Deserialize)]
pub struct GuestInviteForm {
    pub(super) duration_hours: i64,
}

#[derive(Deserialize)]
pub struct GuestTokenForm {
    pub(super) token: String,
}

#[derive(Deserialize)]
pub struct ResetPasswordForm {
    pub(super) password: String,
}

use serde::Deserialize;
