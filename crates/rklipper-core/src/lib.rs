//! `rklipper-core` — the GUI-free heart of the rklipper clipboard manager.
//!
//! This crate intentionally has no GTK or D-Bus dependencies so it can be
//! built and tested headlessly. It provides:
//!
//! * [`store`] — SQLite-backed clipboard history with deduplication, pinned
//!   entries, search filtering and history-size pruning.
//! * [`actions`] — the Klipper-style regex action engine that maps clipboard
//!   content to shell commands.
//! * [`geometry`] — popup placement math that keeps the window on-screen.
//! * [`config`] — TOML configuration loading.

pub mod actions;
pub mod config;
pub mod error;
pub mod geometry;
pub mod store;

pub use actions::{ActionRule, ActionSpec, Actions};
pub use config::Config;
pub use error::{Error, Result};
pub use geometry::{clamp_to_monitor, MonitorRect};
pub use store::{Entry, Store};
