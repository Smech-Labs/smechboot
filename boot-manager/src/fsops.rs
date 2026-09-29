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

/// Copy `src` to `dst` unless `dst` already holds it. A unique kver pins these
/// bytes and every copy is published whole, so an existing file of the same
/// size is the right one; a different size is a copy torn before copies were
/// atomic, and is redone.
pub fn copy_if_absent(src: &Path, dst: &Path) -> Result<(), String> {
    let src_len = fs::metadata(src).map_err(|e| format!("stat {}: {e}", src.display()))?.len();
    if fs::metadata(dst).is_ok_and(|m| m.len() == src_len) {
        crate::vlog!("{} is already there", dst.display());
        return Ok(());
    }
    copy(src, dst)
}

/// Copy `src` over `dst`, published whole.
pub fn copy(src: &Path, dst: &Path) -> Result<(), String> {
    crate::vlog!("copy {} -> {}", src.display(), dst.display());
    let copied = fs::File::open(src).and_then(|mut f| crate::atomic::write_from(dst, &mut f));
    copied.map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))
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

/// A file's trimmed contents, or None when it is absent or blank.
pub fn read_trimmed(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let t = s.trim();
            Ok((!t.is_empty()).then(|| t.to_string()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}
