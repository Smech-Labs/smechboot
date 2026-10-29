//! ESP seam.
//!
//! Firmware cannot read erofs, so each kept kernel still needs plain
//! `vmlinuz`/`initrd` copies and a bootloader entry on the FAT ESP (or an ext4
//! `/boot` on the XBOOTLDR split). Both inputs are handed in already resolved --
//! `vmlinuz` as a path into boot-manager's cache, the initrd as a resolved
//! artifact -- so this is a pure byte placer: it never reads `/usr` and never
//! generates an initrd. Mirrors clr-boot-manager's copy-to-ESP step.

use std::path::Path;

use crate::initrd::InitrdArtifact;
use crate::kernel::Kernel;
use crate::policy::Saved;
use crate::Error;

/// What the loader's saved default names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultEntry {
    Unset,
    /// One of our entries, as its kver.
    Ours(String),
    /// An entry id outside our token: another OS, or another installation.
    Foreign(String),
}

impl DefaultEntry {
    pub fn as_saved(&self) -> Saved<'_> {
        match self {
            DefaultEntry::Unset => Saved::Unset,
            DefaultEntry::Ours(kver) => Saved::Ours(kver),
            DefaultEntry::Foreign(_) => Saved::Foreign,
        }
    }
}

pub trait EspWriter {
    /// Ensure the ESP has a `vmlinuz` copy and a boot entry for this kernel:
    /// `vmlinuz` copied from the cache path, and -- when `initrd` is `Some` --
    /// its bytes placed and an `initrd` line written. `None` is the no-initrd
    /// tier: the entry omits `initrd` and any stale copy is cleared. Idempotent;
    /// only writes on change, where a [fresh](InitrdArtifact::fresh) initrd
    /// counts as one.
    fn ensure(
        &mut self,
        kernel: &Kernel,
        vmlinuz: &Path,
        initrd: Option<&InitrdArtifact>,
    ) -> Result<(), Error>;

    /// Remove the ESP copy and boot entry for this kernel.
    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error>;

    /// The current saved default entry (systemd-boot `LoaderEntryDefault`).
    /// Lets the manager honor a user's menu pick instead of overwriting it.
    fn default_entry(&self) -> Result<DefaultEntry, Error>;

    /// Set the saved default boot entry. A later `d` at the menu overwrites it.
    /// The manager calls this to seed an unset default, repair a dangling one,
    /// or move its own earlier seed onto a newer proven kernel -- never to
    /// clobber a pick a user made.
    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error>;

    /// Boot this kernel once, on the next start only (systemd-boot
    /// `LoaderEntryOneShot`), so an unproven kernel is tried without becoming
    /// the default. Returns false, arming nothing, when the loader has already
    /// spent every boot-counting try on it.
    fn arm_trial(&mut self, kernel: &Kernel) -> Result<bool, Error>;
}
