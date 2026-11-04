//! Early microcode, prepended to whatever initrd the configured tier resolves.
//!
//! The kernel takes microcode at boot from exactly one runtime place: an
//! uncompressed cpio at the very front of the initrd, holding
//! `kernel/x86/microcode/GenuineIntel.bin` and `AuthenticAMD.bin`. Both loaders
//! scan their blob for the running CPU's patch, so each file is simply every
//! image of that vendor concatenated, as dracut builds it. The images come from
//! `{sysroot}/usr/lib/firmware/{intel,amd}-ucode`, whatever packages put there.
//!
//! This is a layer over the tiers rather than a template's job so that every
//! shape carries it: a generated initrd, a prebuilt one copied into place, and
//! the no-initrd tier, where the microcode cpio becomes the whole initrd. With
//! no `/init` in it the kernel mounts root itself, exactly as it would with no
//! initrd at all.
//!
//! The combined bytes are cached beside the tier's own under
//! `<state>/initrds/<kver>/ucode/<key>.img`, keyed by the inner artifact's key
//! and the microcode cpio's bytes. A microcode package update therefore changes
//! the key, and the ESP recopies every kept kernel's initrd.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::initrd::{InitrdArtifact, InitrdProvider};
use crate::kernel::{self, Kernel};
use crate::vlog;
use crate::Error;

/// Where the images live under a sysroot.
pub const FIRMWARE_DIR: &str = "usr/lib/firmware";

const DIRS: [&str; 3] = ["kernel", "kernel/x86", "kernel/x86/microcode"];

/// The early cpio for the images under `firmware`, or `None` when it holds
/// none. Deterministic: the same images yield the same bytes.
pub fn early_cpio(firmware: &Path) -> Result<Option<Vec<u8>>, Error> {
    let intel = concat(&firmware.join("intel-ucode"), is_intel_image)?;
    let amd = concat(&firmware.join("amd-ucode"), is_amd_image)?;
    if intel.is_empty() && amd.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    let mut ino = 0;
    for d in DIRS {
        ino += 1;
        entry(&mut out, ino, d, 0o040755, &[]);
    }
    for (name, data) in [("GenuineIntel.bin", &intel), ("AuthenticAMD.bin", &amd)] {
        if !data.is_empty() {
            ino += 1;
            entry(&mut out, ino, &format!("kernel/x86/microcode/{name}"), 0o100644, data);
        }
    }
    entry(&mut out, 0, "TRAILER!!!", 0, &[]);
    Ok(Some(out))
}

/// Intel names each image by its CPU signature, `ff-mm-ss` in hex.
fn is_intel_image(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 8
        && b[2] == b'-'
        && b[5] == b'-'
        && [0, 1, 3, 4, 6, 7].iter().all(|&i| b[i].is_ascii_hexdigit())
}

/// AMD ships one container per family; linux-firmware puts a detached `.asc`
/// signature beside each, which must stay out of the blob.
fn is_amd_image(name: &str) -> bool {
    name.starts_with("microcode_amd") && name.ends_with(".bin")
}

/// Every regular file in `dir` whose name passes `keep`, in name order. A
/// missing directory is a vendor nobody installed images for.
fn concat(dir: &Path, keep: fn(&str) -> bool) -> Result<Vec<u8>, Error> {
    let mut names: Vec<PathBuf> = crate::fsops::read_dir_or_empty(dir)
        .map_err(Error::Initrd)?
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().is_some_and(keep))
        .map(|e| e.path())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for path in names {
        let bytes = fs::read(&path).map_err(|e| Error::Initrd(format!("read {}: {e}", path.display())))?;
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// One newc entry: a 110-byte ASCII header, the NUL-terminated name and the
/// data, each padded to four bytes.
fn entry(out: &mut Vec<u8>, ino: u32, name: &str, mode: u32, data: &[u8]) {
    let nlink = if mode & 0o040000 != 0 { 2 } else { 1 };
    let fields = [ino, mode, 0, 0, nlink, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
    out.extend_from_slice(b"070701");
    for f in fields {
        out.extend_from_slice(format!("{f:08x}").as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    pad(out);
    out.extend_from_slice(data);
    pad(out);
}

fn pad(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Wraps a tier, prepending the early cpio to what it resolves.
pub struct Microcode<P: InitrdProvider> {
    inner: P,
    /// Initrd cache root: `<state>/initrds`, shared with the host tier.
    dir: PathBuf,
    /// `None` passes the inner tier through untouched.
    firmware: Option<PathBuf>,
    /// Built on first use and reused for every kernel in the pass.
    cpio: Option<Option<Vec<u8>>>,
}

impl<P: InitrdProvider> Microcode<P> {
    /// Read images from `{sysroot}/usr/lib/firmware`; cache under `state_dir`.
    pub fn new(inner: P, state_dir: impl Into<PathBuf>, sysroot: impl AsRef<Path>) -> Self {
        Microcode {
            inner,
            dir: state_dir.into().join("initrds"),
            firmware: Some(sysroot.as_ref().join(FIRMWARE_DIR)),
            cpio: None,
        }
    }

    /// A pass-through: `[initrd] microcode = "none"`.
    pub fn disabled(inner: P) -> Self {
        Microcode { inner, dir: PathBuf::new(), firmware: None, cpio: None }
    }

    pub fn inner(&self) -> &P {
        &self.inner
    }

    fn cpio(&mut self) -> Result<Option<&[u8]>, Error> {
        let Some(firmware) = &self.firmware else {
            return Ok(None);
        };
        if self.cpio.is_none() {
            let built = early_cpio(firmware)?;
            match &built {
                Some(c) => vlog!("microcode: {} bytes from {}", c.len(), firmware.display()),
                None => vlog!("microcode: no images under {}", firmware.display()),
            }
            self.cpio = Some(built);
        }
        Ok(self.cpio.as_ref().and_then(|c| c.as_deref()))
    }
}

impl<P: InitrdProvider> InitrdProvider for Microcode<P> {
    /// The inner tier's, then the `ucode/` images: the same directory as the
    /// host tier's, which removing twice leaves the same.
    fn retain(&mut self, keep: &BTreeSet<String>) -> Result<(), Error> {
        self.inner.retain(keep)?;
        if self.firmware.is_some() {
            crate::initrd::retain_kvers(&self.dir, keep)?;
        }
        Ok(())
    }

    fn resolve(&mut self, kernel: &Kernel, modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        let inner = self.inner.resolve(kernel, modules_dir)?;
        self.prepend(kernel, inner)
    }

    /// The microcode cpio is keyed by its own bytes, so only the inner tier
    /// has anything to rebuild.
    fn regenerate(&mut self, kernel: &Kernel, modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        let inner = self.inner.regenerate(kernel, modules_dir)?;
        self.prepend(kernel, inner)
    }
}

impl<P: InitrdProvider> Microcode<P> {
    fn prepend(&mut self, kernel: &Kernel, inner: Option<InitrdArtifact>) -> Result<Option<InitrdArtifact>, Error> {
        let udir = self.dir.join(&kernel.kver).join("ucode");
        let Some(cpio) = self.cpio()? else {
            return Ok(inner);
        };
        kernel::valid_kver(&kernel.kver).map_err(Error::Initrd)?;
        let key = combined_key(cpio, inner.as_ref().map(|a| a.key.as_str()));
        let out = udir.join(format!("{key}.img"));
        // A rebuilt inner image keeps its key, and so would the combination:
        // only its freshness says the cached combination holds the old bytes.
        let inner_fresh = inner.as_ref().is_some_and(|a| a.fresh);
        if out.exists() && !inner_fresh {
            vlog!("microcode: cache hit {}", out.display());
            return Ok(Some(InitrdArtifact { path: out, key, fresh: false }));
        }

        let mut bytes = cpio.to_vec();
        if let Some(art) = &inner {
            let tail = fs::read(&art.path)
                .map_err(|e| Error::Initrd(format!("read {}: {e}", art.path.display())))?;
            bytes.extend_from_slice(&tail);
        }
        crate::fsops::mkdir_p(&udir).map_err(Error::Initrd)?;
        for entry in crate::fsops::read_dir_or_empty(&udir).map_err(Error::Initrd)? {
            if entry.path() != out {
                if let Err(e) = crate::fsops::remove_file_idem(&entry.path()) {
                    eprintln!("warning: cannot remove a superseded initrd: {e}");
                }
            }
        }
        crate::atomic::write(&out, &bytes)
            .map_err(|e| Error::Initrd(format!("write {}: {e}", out.display())))?;
        vlog!("microcode: wrote {}", out.display());
        Ok(Some(InitrdArtifact { path: out, key, fresh: true }))
    }
}

/// FNV-1a over the cpio and the inner key, the same non-cryptographic cache key
/// the host tier uses.
fn combined_key(cpio: &[u8], inner: Option<&str>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let tag: &[u8] = if inner.is_some() { b"I" } else { b"N" };
    for &b in tag.iter().chain(inner.unwrap_or("").as_bytes()).chain(b"\0").chain(cpio) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("u{h:016x}")
}
