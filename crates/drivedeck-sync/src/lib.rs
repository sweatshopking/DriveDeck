//! DriveDeck's sync program for Nextcloud. It runs without any window, as a service of its own, and speaks
//! as the OneDrive client does (options, settings, what it prints), so the app treats both alike.
//!
//! `plan` decides and touches nothing; `local`, `dav`, and `store` know this computer, the server, and what was
//! last the same on both; `engine` puts them together.

// (the things' numbers are what these loops are about)
#![allow(clippy::needless_range_loop)]

pub mod dav;
pub mod engine;
pub mod gate;
pub mod lines;
pub mod local;
pub mod names;
pub mod plan;
pub mod push;
pub mod run;
pub mod scope;
pub mod server;
pub mod store;
pub mod watch;
