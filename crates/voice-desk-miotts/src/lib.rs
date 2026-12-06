//! Pure Rust `MioTTS` supervisor library.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

pub mod audio;
pub mod config;
pub mod http;
pub mod lease;
pub mod llm;
pub mod models;
pub mod presets;
pub mod runtime;
pub mod text;
pub mod worker;
