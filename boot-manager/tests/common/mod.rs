//! Shared test support: a dependency-free RAII temp directory replacing
//! `tempfile::TempDir`. Each call gets a process-unique dir under the system
//! temp dir, removed on drop. Ported from ca-trust's `tmpdir.rs` -- the same
//! rustix/std-only pattern that lets the crate drop tempfile (and its
//! fastrand/getrandom/once_cell stack) from the distro's Rust surface.

#![allow(dead_code)] // each test binary uses only some of these entry points

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new() -> io::Result<TempDir> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("boot-manager-test-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(TempDir { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Free-function form matching `tempfile::tempdir()`.
pub fn tempdir() -> io::Result<TempDir> {
    TempDir::new()
}
