//! Kernel-slice store seam.
//!
//! A kernel is an immutable, signed erofs slice carrying `vmlinuz`, the matching
//! `/lib/modules/<kver>` tree, config, and System.map. "Installing" a kernel is
//! referencing a slice; GC is unreferencing it. Nothing here ever mutates a live
//! tree in place -- that is the whole point versus clr-boot-manager's `rm -rf`
//! of `/usr/lib/modules/<kver>`.

use std::collections::BTreeMap;

use crate::kernel::Kernel;
use crate::Error;

pub trait SliceStore {
    /// All kernel slices currently referenced/known to the store.
    fn list(&self) -> Result<Vec<Kernel>, Error>;

    /// The current vendor selection (the "tip") per type, as kver. Sourced from
    /// the `default-<type>` reference, never from version comparison.
    fn tips(&self) -> Result<BTreeMap<String, String>, Error>;

    /// Mount/expose a kernel slice's `/lib/modules/<kver>` so the running and
    /// staged kernels can load modules. Idempotent.
    fn reference(&mut self, kernel: &Kernel) -> Result<(), Error>;

    /// Drop a slice reference. The content-addressed backing bytes are reclaimed
    /// once no reference remains. Atomic; never edits a live tree.
    fn unreference(&mut self, kernel: &Kernel) -> Result<(), Error>;
}
