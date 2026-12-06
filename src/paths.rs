// SPDX-License-Identifier: MIT

//! Where devclown keeps its own files.

use std::env;
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::PREFIX;

/// devclown's directory of one of the XDG kinds: under what `var` says when
/// it is set (`XDG_CACHE_HOME`, say), else under `fallback` in the home
/// directory (`.cache`).
pub fn user_dir(var: &str, fallback: &str) -> Result<PathBuf> {
    let base = match env::var_os(var).filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
            Path::new(&home).join(fallback)
        }
    };
    Ok(base.join(PREFIX))
}

/// Creates a directory, with what leads to it, for the user's eyes only.
pub fn create_private(dir: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}
