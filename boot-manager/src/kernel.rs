//! Kernel identity.

/// A kernel "type" is the source-package family the kernel came from:
/// `stable`, `lts-6.18`, `mainline-debug`. Retention is computed independently
/// per type, which is what lets a user keep several flavors installed at once
/// and choose between them at the boot menu.
pub type KernelType = String;

/// One installed kernel artifact (a kernel slice).
///
/// `kver` is the kernel's own `uname -r`, which MUST be unique across types --
/// every flavor bakes a distinct `CONFIG_LOCALVERSION` (e.g. `6.18.2-stable`).
/// Modules live at `/lib/modules/<kver>` inside the slice, so a collision would
/// silently clobber another flavor's module tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    pub kver: String,
    pub ktype: KernelType,
    /// Monotonic ordering within a type; higher is newer. Never compared across
    /// types.
    pub release: u64,
    /// A success marker exists for this kver (see [`crate::journal`]).
    pub booted_ok: bool,
}

impl Kernel {
    pub fn new(kver: impl Into<String>, ktype: impl Into<String>, release: u64) -> Self {
        Kernel { kver: kver.into(), ktype: ktype.into(), release, booted_ok: false }
    }

    pub fn booted(mut self, ok: bool) -> Self {
        self.booted_ok = ok;
        self
    }
}

/// Reject a kver that would escape a per-kver directory; real kvers never
/// contain these. Every backend that turns an externally-supplied kver into a
/// path guards with this, wrapping the message in its own [`crate::Error`]
/// variant.
pub fn valid_kver(kver: &str) -> Result<(), String> {
    if kver.is_empty() || kver == "." || kver == ".." || kver.contains('/') || kver.contains('\0') {
        return Err(format!("invalid kver: {kver:?}"));
    }
    Ok(())
}
