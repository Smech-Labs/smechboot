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
    /// Fingerprint of the modules built on this machine for this kernel (DKMS
    /// and the like, in the cache's overlay upper), or None when there are
    /// none. Filled from the cache, as `booted_ok` is from the journal.
    pub local_modules: Option<String>,
}

impl Kernel {
    pub fn new(kver: impl Into<String>, ktype: impl Into<String>, release: u64) -> Self {
        Kernel { kver: kver.into(), ktype: ktype.into(), release, booted_ok: false, local_modules: None }
    }

    pub fn booted(mut self, ok: bool) -> Self {
        self.booted_ok = ok;
        self
    }
}

/// Accept only what a `uname -r` is made of. The kver becomes a path component,
/// is joined into overlay mount options (where `,` or `:` would add options or
/// layers) and is written into BLS entry lines (where a newline would add
/// keys). A tail of `+N` or `+N-M` is refused too: in an entry filename that is
/// systemd-boot's boot counter, so the loader would count it down and the kver
/// would read back without it. Every backend that takes an external kver guards
/// with this, wrapping the message in its own [`crate::Error`] variant.
pub fn valid_kver(kver: &str) -> Result<(), String> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"._+~-".contains(&b);
    if kver.is_empty() || kver == "." || kver == ".." || kver.len() > 255 || !kver.bytes().all(allowed) {
        return Err(format!("invalid kver: {kver:?}"));
    }
    if kver.rsplit_once('+').is_some_and(|(_, tail)| looks_like_counter(tail)) {
        return Err(format!("invalid kver: {kver:?} ends in what reads as a boot counter"));
    }
    Ok(())
}

fn looks_like_counter(s: &str) -> bool {
    let digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    match s.split_once('-') {
        Some((left, done)) => digits(left) && digits(done),
        None => digits(s),
    }
}
