//! Liner Notes engine, independent of Tauri so it can be tested on its own.

pub mod app;
pub mod auth;
pub mod broadcaster;
pub mod chat;
pub mod engine;
pub mod errors;
pub mod glue;
pub mod keys;
pub mod llm;
pub mod player;
pub mod queue;
pub mod research;
pub mod secrets;
pub mod store;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tts;
pub mod types;
