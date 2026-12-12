//! Matrix backend for Ferrolattice.
//!
//! This crate contains no UI code. The UI talks to the backend only through
//! typed [`Command`]s and [`Event`]s sent over channels; see [`spawn`].

// The backend must never panic on bad input or I/O; return `CoreError` instead.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

// The Matrix SDK is wired in with the Matrix step (Prompt 3). It is already a
// dependency so that the full tree is built and checked on every platform in CI.
use matrix_sdk as _;
use matrix_sdk_ui as _;

mod backend;
mod error;
mod message;

pub use backend::{BackendHandle, EventReceiver, spawn};
pub use error::CoreError;
pub use message::{Command, Event};
