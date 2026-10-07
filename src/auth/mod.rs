//! Authentication flows split by account and session concerns.

mod forms;
mod guest;
mod invites;
mod password;
mod registration;
mod session;
#[cfg(test)]
mod tests;
mod users;

#[allow(unused_imports)]
pub use forms::{
    GuestInviteForm, GuestTokenForm, InviteForm, LoginForm, ResetPasswordForm, SignupForm,
    SignupQuery,
};
pub use guest::{create_guest_invite, guest_claim, guest_login_page};
pub use invites::{create_invite, invite_page};
pub use password::{login, login_page, password_hash};
pub use registration::{signup, signup_page};
pub use session::{active_user, current_user, is_admin, is_guest, logout};
pub use users::{remove_user, reset_user_password};

#[cfg(test)]
pub(crate) use password::verify_password;

pub fn invites_enabled(state: &crate::state::AppState) -> bool {
    state.config.admin_username.is_some() || state.config.invite_secret.is_some()
}
