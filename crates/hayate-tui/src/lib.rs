//! Hayate TUI library.
//!
//! The dashboard is split into a terminal-independent core and a thin event
//! loop, so the state machine, data collectors, actions and renderers can be
//! tested and embedded without a pseudo-terminal:
//!
//! - [`app`] — state machine: key handling, overlays, palette, refresh logic.
//! - [`model`] — tabs, filters, commands and pure list helpers.
//! - [`data`] — read-only collectors for state, plans, events, logs and share.
//! - [`actions`] — mutations: start/stop/kill/delete/clone/view/ssh.
//! - [`ui`] — ratatui renderers for each tab and modal overlay.
//! - [`input`], [`charts`], [`theme`] — reusable formatting and input helpers.

pub mod actions;
pub mod app;
pub mod charts;
pub mod data;
pub mod input;
pub mod model;
pub mod theme;
pub mod ui;
