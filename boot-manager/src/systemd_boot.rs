//! systemd-boot ESP adapter: the concrete [`EspWriter`] backend.
//!
//! It "rolls" the boot menu to mirror the keep-set -- writing one BLS Type 1
//! entry per kept kernel plus `loader.conf`, copying `vmlinuz`/`initrd` out of
//! boot-manager's cache onto `$BOOT`, and retiring entries on reap. `$BOOT` is
//! the FAT ESP or, on the XBOOTLDR split, the ext4 `/boot`; the layout is
//! identical either way.
//!
//! Layout (kernel-install conventions):
//!
//! ```text
//! $BOOT/loader/loader.conf                     default @saved + timeout
//! $BOOT/loader/entries/<token>-<kver>.conf     one BLS Type 1 entry per kernel
//! $BOOT/<token>/<kver>/linux                    vmlinuz copy
//! $BOOT/<token>/<kver>/initrd                   initrd copy (microcode prepended)
//! ```
//!
//! A unique kver (distinct `CONFIG_LOCALVERSION` per type) pins one kernel's
//! bytes, so a `$BOOT/<token>/<kver>/` directory that already exists holds
//! exactly the right `vmlinuz`/`initrd` -- existence is sufficient to skip a
//! recopy. That is what makes `ensure` cheap and idempotent without hashing tens
//! of MB each pass.
//!
//! The saved default (systemd-boot `default @saved` / `LoaderEntryDefault`) is
//! firmware state, not a `$BOOT` file, so it sits behind the [`EntryDefault`]
//! seam: [`EfiVarEntryDefault`] for real hardware, [`MemoryEntryDefault`] for
//! tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::esp::EspWriter;
use crate::initrd::InitrdArtifact;
use crate::kernel::Kernel;
use crate::vlog;
use crate::Error;

/// systemd-boot loader GUID, for the `LoaderEntryDefault` EFI variable.
const LOADER_GUID: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// Read/write the saved default entry id (systemd-boot `default @saved`). The
/// id is the entry's `.conf` filename, e.g. `abcd-6.18.2-stable.conf`.
pub trait EntryDefault {
    /// The currently saved default entry id, or None if unset.
    fn get(&self) -> Result<Option<String>, Error>;
    /// Persist `entry_id` as the saved default.
    fn set(&mut self, entry_id: &str) -> Result<(), Error>;
}

#[derive(Debug, Clone)]
pub struct SystemdBootConfig {
    /// `$BOOT`: the FAT ESP mount, or the ext4 `/boot` on the XBOOTLDR split.
    pub boot_root: PathBuf,
    /// Entry token (kernel-install `$KERNEL_INSTALL_ENTRY_TOKEN`); usually the
    /// machine-id. Namespaces entries and on-`$BOOT` kernel directories.
    pub entry_token: String,
    /// Kernel command line, emitted as the entry `options` line.
    pub cmdline: String,
    /// `loader.conf` menu timeout, in seconds.
    pub timeout: u32,
}

pub struct SystemdBootEsp<D: EntryDefault> {
    cfg: SystemdBootConfig,
    default: D,
}

impl<D: EntryDefault> SystemdBootEsp<D> {
    pub fn new(cfg: SystemdBootConfig, default: D) -> Self {
        SystemdBootEsp { cfg, default }
    }

    fn entry_id(&self, kver: &str) -> String {
        format!("{}-{}.conf", self.cfg.entry_token, kver)
    }

    fn entry_path(&self, kver: &str) -> PathBuf {
        self.cfg.boot_root.join("loader/entries").join(self.entry_id(kver))
    }

    /// `$BOOT`-relative directory holding a kernel's copied image + initrd.
    fn kernel_dir(&self, kver: &str) -> PathBuf {
        self.cfg.boot_root.join(&self.cfg.entry_token).join(kver)
    }

    /// Map a saved entry id back to its kver, but only if it belongs to our
    /// token (a foreign default is reported as unset so the manager re-seeds).
    fn kver_of(&self, entry_id: &str) -> Option<String> {
        let stem = entry_id.strip_suffix(".conf").unwrap_or(entry_id);
        stem.strip_prefix(&format!("{}-", self.cfg.entry_token)).map(str::to_string)
    }

    fn entry_contents(&self, kernel: &Kernel, has_initrd: bool) -> String {
        let token = &self.cfg.entry_token;
        let kver = &kernel.kver;
        // Emitted only for tiers that produce an initrd; the no-initrd tier drops
        // the line so firmware boots vmlinuz directly.
        let initrd_line = if has_initrd {
            format!("initrd     /{token}/{kver}/initrd\n")
        } else {
            String::new()
        };
        // `sort-key` groups by type; systemd-boot orders same-key entries by the
        // `version` field, newest first -- so menu order is policy-controlled.
        format!(
            "title      {ktype} {kver}\n\
             version    {kver}\n\
             sort-key   {ktype}\n\
             machine-id {token}\n\
             linux      /{token}/{kver}/linux\n\
             {initrd_line}\
             options    {cmdline}\n",
            ktype = kernel.ktype,
            cmdline = self.cfg.cmdline,
        )
    }

    fn loader_conf_contents(&self) -> String {
        format!("default @saved\ntimeout {}\n", self.cfg.timeout)
    }

    fn ensure_loader_conf(&self) -> Result<(), Error> {
        let path = self.cfg.boot_root.join("loader/loader.conf");
        write_if_changed(&path, self.loader_conf_contents().as_bytes())
    }
}

impl<D: EntryDefault> EspWriter for SystemdBootEsp<D> {
    fn ensure(
        &mut self,
        kernel: &Kernel,
        vmlinuz: &Path,
        initrd: Option<&InitrdArtifact>,
    ) -> Result<(), Error> {
        let kver = &kernel.kver;
        let dir = self.kernel_dir(kver);
        mkdir_p(&dir)?;

        // Existence == correct bytes, because a unique kver pins this kernel's
        // content; no recopy needed when the destination is already present.
        let dst_linux = dir.join("linux");
        if !dst_linux.exists() {
            vlog!("esp: copy {} -> {}", vmlinuz.display(), dst_linux.display());
            copy(vmlinuz, &dst_linux)?;
        } else {
            vlog!("esp: {} is already there", dst_linux.display());
        }
        let dst_initrd = dir.join("initrd");
        match initrd {
            Some(art) if !dst_initrd.exists() => {
                vlog!("esp: copy {} -> {}", art.path.display(), dst_initrd.display());
                copy(&art.path, &dst_initrd)?
            }
            Some(_) => vlog!("esp: {} is already there", dst_initrd.display()),
            // No-initrd tier: clear a copy left by a prior tiered config so the
            // entry never points at a dead file.
            None => {
                if dst_initrd.exists() {
                    vlog!("esp: rm {} (no-initrd tier)", dst_initrd.display());
                }
                remove_file_idem(&dst_initrd)?
            }
        }

        let entry = self.entry_path(kver);
        mkdir_p(entry.parent().unwrap())?;
        vlog!("esp: entry {}", entry.display());
        write_if_changed(&entry, self.entry_contents(kernel, initrd.is_some()).as_bytes())?;

        self.ensure_loader_conf()
    }

    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error> {
        vlog!("esp: rm {}", self.entry_path(&kernel.kver).display());
        remove_file_idem(&self.entry_path(&kernel.kver))?;
        vlog!("esp: rm -r {}", self.kernel_dir(&kernel.kver).display());
        remove_dir_idem(&self.kernel_dir(&kernel.kver))
    }

    fn default_entry(&self) -> Result<Option<String>, Error> {
        Ok(self.default.get()?.and_then(|id| self.kver_of(&id)))
    }

    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error> {
        let id = self.entry_id(&kernel.kver);
        vlog!("esp: saved default -> {id}");
        self.default.set(&id)
    }
}

// --- saved-default backends -------------------------------------------------

/// In-memory [`EntryDefault`] for tests and dry runs.
#[derive(Debug, Default, Clone)]
pub struct MemoryEntryDefault {
    pub current: Option<String>,
}

impl EntryDefault for MemoryEntryDefault {
    fn get(&self) -> Result<Option<String>, Error> {
        Ok(self.current.clone())
    }
    fn set(&mut self, entry_id: &str) -> Result<(), Error> {
        self.current = Some(entry_id.to_string());
        Ok(())
    }
}

/// Real `LoaderEntryDefault` access. Reads efivarfs directly (safe); writes via
/// `bootctl set-default`, which handles the efivarfs immutable flag. Both
/// require a systemd-boot UEFI environment and are not exercised by unit tests.
#[derive(Debug, Clone)]
pub struct EfiVarEntryDefault {
    efivars: PathBuf,
}

impl Default for EfiVarEntryDefault {
    fn default() -> Self {
        EfiVarEntryDefault { efivars: PathBuf::from("/sys/firmware/efi/efivars") }
    }
}

impl EntryDefault for EfiVarEntryDefault {
    fn get(&self) -> Result<Option<String>, Error> {
        let path = self.efivars.join(format!("LoaderEntryDefault-{LOADER_GUID}"));
        let raw = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::Esp(format!("read {}: {e}", path.display()))),
        };
        // efivarfs prefixes a 4-byte attribute word; the value is a NUL-
        // terminated UTF-16LE string.
        let data = raw.get(4..).unwrap_or(&[]);
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .take_while(|&u| u != 0)
            .collect();
        if units.is_empty() {
            return Ok(None);
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    fn set(&mut self, entry_id: &str) -> Result<(), Error> {
        vlog!("exec bootctl set-default {entry_id}");
        let status = Command::new("bootctl")
            .arg("set-default")
            .arg(entry_id)
            .status()
            .map_err(|e| Error::Esp(format!("spawn bootctl: {e}")))?;
        if !status.success() {
            return Err(Error::Esp(format!("bootctl set-default {entry_id} failed: {status}")));
        }
        Ok(())
    }
}

// --- filesystem helpers -----------------------------------------------------

fn mkdir_p(dir: &Path) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(|e| Error::Esp(format!("mkdir {}: {e}", dir.display())))
}

fn copy(src: &Path, dst: &Path) -> Result<(), Error> {
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| Error::Esp(format!("copy {} -> {}: {e}", src.display(), dst.display())))
}

/// Write only when the contents differ, honoring the "writes on change" rule.
fn write_if_changed(path: &Path, contents: &[u8]) -> Result<(), Error> {
    if let Ok(existing) = fs::read(path) {
        if existing == contents {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        mkdir_p(parent)?;
    }
    crate::atomic::write(path, contents).map_err(|e| Error::Esp(format!("write {}: {e}", path.display())))
}

fn remove_file_idem(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Esp(format!("rm {}: {e}", path.display()))),
    }
}

fn remove_dir_idem(path: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Esp(format!("rm -r {}: {e}", path.display()))),
    }
}
