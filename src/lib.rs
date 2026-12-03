//! af.rs: automatic file rename service.
//!
//! Watches input folders and renames, hardlinks, moves, copies or symlinks files into a tidy
//! library layout, using metadata parsed from file names and (optionally) looked up online.

pub mod action;
pub mod audiobook;
pub mod classify;
pub mod config;
pub mod extras;
pub mod identify;
pub mod journal;
pub mod meta;
pub mod parse;
pub mod pipeline;
pub mod review;
pub mod store;
pub mod template;
pub mod watcher;
pub mod web;
