//! What the operating system hands the desktop app: `magnet:` links, `ndm:`
//! links and `.torrent` files, and how NDM registers itself to receive them.
//!
//! Everything here is pure or touches only the files and registry keys named
//! in [`register`]. A link only ever *opens the add dialog* (see
//! `docs/ndm-scheme.md`); nothing in this crate starts a download.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod player;
pub mod register;
mod target;

pub use target::{Launch, LinkError, MAX_ARG_BYTES, Target, is_local, parse_arg, parse_ndm_scheme};
