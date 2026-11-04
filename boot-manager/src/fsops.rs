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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A file `f` and a directory `d`: each error below is a file/directory
    /// mismatch, so it fails the same way under root.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("boot-manager-fsops-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("d")).unwrap();
        fs::write(dir.join("f"), b"x").unwrap();
        dir
    }

    #[test]
    fn errors_name_the_path_and_never_pass_for_absent() {
        let dir = scratch("errors");
        let (f, d) = (dir.join("f"), dir.join("d"));
        let missing = dir.join("missing");

        assert!(mkdir_p(&f.join("sub")).unwrap_err().starts_with("mkdir "));
        assert!(copy_if_absent(&missing, &d.join("x")).unwrap_err().starts_with("stat "));
        assert!(copy(&f, &f.join("x")).unwrap_err().starts_with("copy "));
        assert!(write_if_changed(&f.join("x"), b"y").unwrap_err().starts_with("mkdir "));
        assert!(write_if_changed(&d, b"y").unwrap_err().starts_with("write "));
        assert!(remove_file_idem(&d).unwrap_err().starts_with("rm "));
        assert!(remove_dir_idem(&f).unwrap_err().starts_with("rm -r "));
        assert!(read_dir_or_empty(&f).unwrap_err().starts_with("read dir "));
        assert!(read_trimmed(&d).unwrap_err().starts_with("read "));

        assert_eq!(remove_file_idem(&missing), Ok(()));
        assert_eq!(remove_dir_idem(&missing), Ok(()));
        assert!(read_dir_or_empty(&missing).unwrap().is_empty());
        assert_eq!(read_trimmed(&missing), Ok(None));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_if_changed_skips_identical_contents() {
        let dir = scratch("unchanged");
        let f = dir.join("f");
        let before = fs::metadata(&f).unwrap().ino();
        write_if_changed(&f, b"x").unwrap();
        assert_eq!(fs::metadata(&f).unwrap().ino(), before, "an atomic write would have replaced the inode");
        write_if_changed(&f, b"  \n").unwrap();
        assert_eq!(read_trimmed(&f), Ok(None), "blank reads as absent");
        fs::remove_dir_all(&dir).unwrap();
    }
}
