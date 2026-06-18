//! ESP seam.
//!
//! Firmware cannot read erofs, so each kept kernel still needs plain `vmlinuz`
//! + `initrd` copies and a bootloader entry on the FAT ESP. These copies are
//! the one mutable, non-slice surface; sourced from the kernel slice. This
//! mirrors clr-boot-manager's copy-to-ESP step.

use crate::kernel::Kernel;
use crate::Error;

pub trait EspWriter {
    /// Ensure the ESP has a `vmlinuz`/`initrd` copy and a boot entry for this
    /// kernel, sourced from its slice. Idempotent; only writes on change.
    fn ensure(&mut self, kernel: &Kernel) -> Result<(), Error>;

    /// Remove the ESP copy and boot entry for this kernel.
    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error>;

    /// Set the default boot entry.
    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error>;
}
