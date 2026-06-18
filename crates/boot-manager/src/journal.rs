//! Boot journal seam.
//!
//! Tracks the running kernel and which kvers have *successfully* booted. The
//! success markers live on writable state (`/var`), never in the sealed slice or
//! the ESP. A boot is marked good only after a boot-assessment signal fires
//! (e.g. systemd's `boot-complete.target`), which is what makes "last good"
//! mean good and not merely "last selected".

use crate::Error;

pub trait BootJournal {
    /// The running kernel's `uname -r`, or None if it cannot be determined.
    /// When None, the caller MUST refuse GC.
    fn running_kver(&self) -> Result<Option<String>, Error>;

    /// Whether a success marker exists for this kver.
    fn is_booted_ok(&self, kver: &str) -> Result<bool, Error>;

    /// Record the running kernel as successfully booted. Invoked once per boot
    /// from the boot-assessment unit, before any GC pass.
    fn report_booted(&mut self, kver: &str) -> Result<(), Error>;
}
