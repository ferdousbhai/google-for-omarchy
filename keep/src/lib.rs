//! Google Keep for Omarchy: the notes of a personal Google account as plain
//! Markdown files in `~/Documents/Keep`, kept in step with Keep both ways.
//!
//! - [`api`]: the one call of the phone app's protocol, `changes`.
//! - [`node`]: Keep's nodes as raw JSON, read and patched, never rebuilt.
//! - [`markdown`]: a note's text as a file, and back.
//! - [`plan`]: the sync rules, pure.
//! - [`engine`]: one sync, the folder and the state file.
//! - [`cli`]: the `google-keep` command.

pub mod api;
pub mod cli;
pub mod engine;
pub mod markdown;
pub mod node;
pub mod plan;
