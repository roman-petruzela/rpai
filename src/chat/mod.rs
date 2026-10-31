//! Chat: request handlers, the generation pipeline, prompt and events.

mod events;
mod handlers;
mod pipeline;
mod prompt;

pub use handlers::{chat_handler, chat_stream_handler};
