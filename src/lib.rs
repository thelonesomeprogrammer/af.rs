//! af.rs: automatic file rename service.
//!
//! Watches input folders and renames, hardlinks, moves, copies or symlinks files into a tidy
//! library layout, using metadata parsed from file names and (optionally) looked up online.

pub mod action;
pub mod config;
pub mod journal;
pub mod pipeline;
pub mod template;
