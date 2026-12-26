//! What this crate needs of the system it runs on: processes, search paths and temporary
//! folders. Everything goes through here, so that a system without them needs one other module.

pub(crate) use std::env::{join_paths, split_paths};
pub use std::process::*;

pub fn temp_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}
