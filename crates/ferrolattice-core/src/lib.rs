//! Matrix backend for Ferrolattice.
//!
//! This crate contains no UI code. The UI talks to the backend only through
//! typed [`Command`]s and [`Event`]s sent over channels; see [`spawn`].

// The backend must never panic on bad input or I/O; return `CoreError` instead.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Needed by older rustc releases (e.g. the Flatpak SDK extension): the async
// backend future is deeply nested.
#![recursion_limit = "256"]

mod audio;
mod avatars;
mod backend;
#[cfg(feature = "calls")]
mod calls;
mod chat;
mod config;
mod convert;
mod crypto;
mod error;
mod media;
mod mentions;
mod message;
#[cfg(feature = "mock")]
mod mock;
mod notifications;
mod profile;
mod qr;
mod room;
mod room_list;
mod search;
mod session;
mod spaces;
mod text;
mod verification;
mod voice;
mod voice_session;

pub use backend::{BackendHandle, EventReceiver, spawn, spawn_with};
pub use config::{BackendConfig, MemorySecrets, SecretStorage};
pub use error::{CoreError, UserError};
pub use message::*;

/// Whether [`spawn`] uses the synthetic backend with no persistent session.
pub const MOCK_BACKEND_ENABLED: bool = cfg!(feature = "mock");
