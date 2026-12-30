//! `rocker` is a small Docker-like container tool for Linux.
//!
//! The design is documented in `docs/design/rocker-m1.md`.

#[cfg(not(target_os = "linux"))]
compile_error!("rocker runs on Linux only; on Windows, build and run it inside WSL2");

pub mod cli;
pub mod context;
pub mod digest;
pub mod dockerfile;
pub mod engine;
mod error;
pub mod image;
mod privilege;
pub mod reference;
pub mod registry;
pub mod runtime;
pub mod store;
mod sys;

pub use error::Error;
pub use privilege::Privilege;
