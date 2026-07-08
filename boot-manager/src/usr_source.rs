//! `/usr/lib/kernels` source: the concrete [`KernelSource`] over the kernel
//! package's on-disk layout (see `docs/KERNEL-PACKAGE-CONTRACT.md`).
//!
//! One set of files per kernel, keyed by its `<kver>` (`uname -r`, carrying the
//! flavor's baked `CONFIG_LOCALVERSION`):
//!
//! ```text
//! /usr/lib/kernels/<kver>.erofs          mountable image (vmlinuz + depmod'd modules + config + System.map)
//! /usr/lib/kernels/<kver>.erofs.sig      optional detached signature
//! /usr/lib/kernels/<kver>.meta           TOML sidecar: type + release
//! /usr/lib/kernels/<kver>.devel.erofs    optional build tree (out-of-tree modules)
//! /usr/lib/kernels/default-<type>        symlink -> <kver>.erofs : the per-type vendor tip
//! ```
//!
//! Discovery is a plain directory listing -- identical for FHS and atomic, which
//! differ only in how the files land here; boot-manager never writes under this
//! directory. `<kver>` comes from each filename; type and release come from the
//! `<kver>.meta` sidecar, read with a tiny two-key parser (no TOML dependency,
//! matching the rest of the crate).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::Kernel;
use crate::store::{KernelArtifacts, KernelSource};
use crate::Error;

pub struct UsrKernelSource {
    dir: PathBuf,
}

impl UsrKernelSource {
    /// The canonical location the kernel package installs into.
    pub const DEFAULT_DIR: &'static str = "/usr/lib/kernels";

    /// Source rooted at `dir` (usually [`Self::DEFAULT_DIR`]; a temp dir in tests).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        UsrKernelSource { dir: dir.into() }
    }

    fn erofs(&self, kver: &str) -> PathBuf {
        self.dir.join(format!("{kver}.erofs"))
    }

    /// Directory entries, or empty when the directory does not exist yet -- a
    /// valid state on a freshly composed system with no kernels installed.
    fn entries(&self) -> Result<Vec<fs::DirEntry>, Error> {
        match fs::read_dir(&self.dir) {
            Ok(rd) => rd
                .map(|e| e.map_err(|e| Error::Store(format!("read {}: {e}", self.dir.display()))))
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(Error::Store(format!("read dir {}: {e}", self.dir.display()))),
        }
    }
}

impl KernelSource for UsrKernelSource {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        let mut out = Vec::new();
        for entry in self.entries()? {
            let name = entry.file_name();
            let Some(kver) = name.to_str().and_then(|n| n.strip_suffix(".meta")) else {
                continue;
            };
            if kver.is_empty() {
                continue;
            }
            // Only kernels importable right now: a `.meta` whose image is absent
            // (e.g. mid-transaction) is not yet a candidate.
            if !self.erofs(kver).exists() {
                continue;
            }
            let meta = parse_meta(&entry.path())?;
            out.push(Kernel::new(kver, meta.ktype, meta.release));
        }
        out.sort_by(|a, b| a.kver.cmp(&b.kver));
        Ok(out)
    }

    fn tips(&self) -> Result<BTreeMap<String, String>, Error> {
        let mut tips = BTreeMap::new();
        for entry in self.entries()? {
            let ftype = entry
                .file_type()
                .map_err(|e| Error::Store(format!("stat {}: {e}", entry.path().display())))?;
            if !ftype.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(ktype) = name.to_str().and_then(|n| n.strip_prefix("default-")) else {
                continue;
            };
            if ktype.is_empty() {
                continue;
            }
            // The tip is `default-<type> -> <kver>.erofs`; the kver is the target's
            // stem, never a version comparison.
            let target = fs::read_link(entry.path())
                .map_err(|e| Error::Store(format!("readlink {}: {e}", entry.path().display())))?;
            let kver = target
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".erofs"))
                .ok_or_else(|| {
                    Error::Store(format!(
                        "tip default-{ktype} -> {} is not a <kver>.erofs",
                        target.display()
                    ))
                })?;
            tips.insert(ktype.to_string(), kver.to_string());
        }
        Ok(tips)
    }

    fn artifacts(&self, kver: &str) -> Result<Option<KernelArtifacts>, Error> {
        valid_kver(kver)?;
        let image = self.erofs(kver);
        if !image.exists() {
            return Ok(None);
        }
        let opt = |p: PathBuf| p.exists().then_some(p);
        Ok(Some(KernelArtifacts {
            signature: opt(self.dir.join(format!("{kver}.erofs.sig"))),
            devel: opt(self.dir.join(format!("{kver}.devel.erofs"))),
            image,
        }))
    }
}

struct Meta {
    ktype: String,
    release: u64,
}

/// Parse the two-key `<kver>.meta` sidecar. Full-line `#` comments and blank
/// lines are ignored; unknown keys are ignored so the contract can grow keys
/// without breaking older readers.
fn parse_meta(path: &Path) -> Result<Meta, Error> {
    let text = fs::read_to_string(path).map_err(|e| Error::Store(format!("read {}: {e}", path.display())))?;
    let mut ktype = None;
    let mut release = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, val) = line.split_once('=').ok_or_else(|| meta_err(path, "expected `key = value`"))?;
        match key.trim() {
            "type" => {
                let v = val.trim();
                let s = v
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or_else(|| meta_err(path, "`type` must be a quoted string"))?;
                ktype = Some(s.to_string());
            }
            "release" => {
                let r = val
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| meta_err(path, "`release` must be a non-negative integer"))?;
                release = Some(r);
            }
            _ => {}
        }
    }
    Ok(Meta {
        ktype: ktype.ok_or_else(|| meta_err(path, "missing `type`"))?,
        release: release.ok_or_else(|| meta_err(path, "missing `release`"))?,
    })
}

fn meta_err(path: &Path, msg: &str) -> Error {
    Error::Store(format!("{}: {msg}", path.display()))
}

/// Reject a kver that would escape the kernels dir; real kvers never contain
/// these. Guards [`UsrKernelSource::artifacts`], which takes an external kver.
fn valid_kver(kver: &str) -> Result<(), Error> {
    if kver.is_empty() || kver == "." || kver == ".." || kver.contains('/') || kver.contains('\0') {
        return Err(Error::Store(format!("invalid kver: {kver:?}")));
    }
    Ok(())
}
