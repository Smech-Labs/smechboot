//! Plain filesystem operations shared by the cache and the ESP backends.
//!
//! Both do the same handful of things -- mkdir -p, copy, write only on change,
//! remove idempotently, list a directory that may not exist yet -- and differ
//! only in which [`crate::Error`] variant wraps a failure. So these return the
//! bare message and each caller applies its own variant.

use std::fs;
use std::path::Path;

pub fn mkdir_p(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))
}

pub fn copy(src: &Path, dst: &Path) -> Result<(), String> {
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))
}

/// Write only when the contents differ, honoring the "writes on change" rule.
pub fn write_if_changed(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Ok(existing) = fs::read(path) {
        if existing == contents {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        mkdir_p(parent)?;
    }
    crate::atomic::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn remove_file_idem(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("rm {}: {e}", path.display())),
    }
}

pub fn remove_dir_idem(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("rm -r {}: {e}", path.display())),
    }
}

/// Directory entries, or empty when the directory does not exist yet -- a valid
/// state for a `/usr` with no kernels installed, an unpopulated cache, and an
/// ESP that has never held an entry.
pub fn read_dir_or_empty(dir: &Path) -> Result<Vec<fs::DirEntry>, String> {
    match fs::read_dir(dir) {
        Ok(rd) => rd
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read {}: {e}", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read dir {}: {e}", dir.display())),
    }
}
