//! Pure Rust `MioCodec` + `WavLM` inference worker library.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

pub mod engine;
pub mod istft;
pub mod miocodec;
pub mod paths;
pub mod wavlm;
