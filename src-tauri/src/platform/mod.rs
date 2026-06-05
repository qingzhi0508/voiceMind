//! Platform-specific implementations.
//!
//! This module re-exports platform-specific functions with unified signatures.
//! Callers use `crate::platform::*` without knowing the platform.

#[cfg(windows)]
pub mod windows;
#[cfg(target_os = "macos")]
pub mod macos;

pub mod types;
pub use types::*;

// Re-export the active platform's items
#[cfg(windows)]
pub use windows::*;
#[cfg(target_os = "macos")]
pub use macos::*;
