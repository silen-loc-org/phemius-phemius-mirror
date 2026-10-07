//! Chat request handling, rendering, and debug views.

mod debug;
mod markup;
#[cfg(test)]
mod tests;
mod turn;

pub use debug::{debug_conversations_page, debug_page};
pub use markup::chat_page;
#[allow(unused_imports)]
pub use turn::{ChatForm, ChatRequest, chat};

#[cfg(test)]
pub(super) use markup::{
    assistant_pending_markup, assistant_reply_update_markup, user_message_markup,
};
#[cfg(test)]
pub(super) use turn::chat_request_from_form;
