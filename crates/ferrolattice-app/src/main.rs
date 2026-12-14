//! Ferrolattice desktop app: starts the backend and shows the Slint UI.

// Release builds on Windows are GUI programs without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(target_os = "android")]
fn main() {}

#[cfg(not(target_os = "android"))]
include!("app.rs");
