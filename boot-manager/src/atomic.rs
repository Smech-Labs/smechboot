//! Atomic file writes: stage beside the target, fsync, rename, fsync the parent,
//! so a crash leaves the old file or the whole new one -- every ESP, cache and
//! journal file is trusted as complete once it exists. rustix rather than
//! tempfile, whose `persist` does not fsync.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{Mode, OFlags};

/// Write `contents` to `path` atomically. `path`'s parent directory must already
/// exist (callers `mkdir -p` it first, as they did for the plain write).
pub fn write(path: &Path, mut contents: &[u8]) -> io::Result<()> {
    write_from(path, &mut contents)
}

/// Stream `src` into `path` atomically, as [`write`] does.
pub fn write_from(path: &Path, src: &mut impl Read) -> io::Result<()> {
    let tmp = staging_path(path, false)?;
    let staged = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        io::copy(src, &mut f)?;
        Ok(())
    })();
    let result = staged.and_then(|()| publish(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A fresh same-directory name to stage `path` under. `keep_ext` ends it in
/// `path`'s own extension, for a generator that picks its format from the name;
/// never for a BLS entry, which a loader would read as another `.conf`.
pub fn staging_path(path: &Path, keep_ext: bool) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let ext = match path.extension() {
        Some(e) if keep_ext => format!(".{}", e.to_string_lossy()),
        _ => String::new(),
    };
    Ok(parent.join(format!(".{}.tmp-{}{ext}", name.to_string_lossy(), uniq())))
}

/// Make a fully written staging file `tmp` the file at `path`: fsync it, rename
/// it over `path`, fsync the parent so the rename itself survives a crash.
pub fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    std::fs::File::open(tmp)?.sync_all()?;
    std::fs::rename(tmp, path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory"))?;
    fsync_dir(parent)
}

/// fsync a directory so a rename into it survives a crash. std has no portable
/// dir-fsync, so open the dir read-only and fsync the fd via rustix.
fn fsync_dir(dir: &Path) -> io::Result<()> {
    let fd = rustix::fs::open(dir, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    rustix::fs::fsync(&fd)?;
    Ok(())
}

/// Process-unique suffix for the staging name. No RNG (that is what pulled in
/// fastrand/getrandom via tempfile); the target path is content-keyed, so this
/// only guards against concurrent runs and crash leftovers.
fn uniq() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), nanos, n)
}
