//! Shared plumbing for every velo crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.

pub mod config;
pub mod flight;
pub mod i18n;
pub mod large_pages;
pub mod logging;
pub mod pad;
pub mod phase;
pub mod policy;
pub mod ram_hooks;
pub mod switch;
pub mod thread_policy;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
use std::sync::OnceLock;

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: OnceLock<(u32, u32)> = OnceLock::new();
