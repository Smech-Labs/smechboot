//! `InitrdBackend` dispatch: each variant routes to its tier, and the
//! not-yet-built thin tier fails loudly rather than booting initrd-less.

use std::path::Path;

use boot_manager::host_initrd::{HostInitrd, MemoryGenerator};
use boot_manager::initrd::{InitrdBackend, InitrdProvider, NoInitrd};
use boot_manager::Kernel;
mod common;
use common::TempDir;

fn kernel() -> Kernel {
    Kernel::new("7.1.3-stable", "stable", 4)
}

#[test]
fn none_variant_resolves_to_no_initrd() {
    let mut backend: InitrdBackend<MemoryGenerator> = InitrdBackend::None(NoInitrd);
    assert!(backend.resolve(&kernel(), Path::new("/x")).unwrap().is_none());
}

#[test]
fn host_variant_generates_through_its_backend() {
    let state = TempDir::new().unwrap();
    let template = ["mk", "{kver}", "{output}"].iter().map(|s| s.to_string()).collect();
    let host = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let mut backend = InitrdBackend::Host(host);

    let art = backend.resolve(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    assert!(art.path.exists(), "host tier produced an initrd via the enum");
}

#[test]
fn none_variant_regenerates_and_retains_nothing() {
    let mut backend: InitrdBackend<MemoryGenerator> = InitrdBackend::None(NoInitrd);
    assert!(backend.regenerate(&kernel(), Path::new("/x")).unwrap().is_none());
    backend.retain(&["7.1.3-stable".to_string()].into()).unwrap();
}

#[test]
fn host_variant_regenerates_and_retains_through_its_backend() {
    let state = TempDir::new().unwrap();
    let template = ["mk", "{kver}", "{output}"].iter().map(|s| s.to_string()).collect();
    let host = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let mut backend = InitrdBackend::Host(host);

    let art = backend.regenerate(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    assert!(art.fresh && art.path.exists());
    backend.retain(&std::collections::BTreeSet::new()).unwrap();
    assert!(!art.path.exists(), "retain reached the host tier's cache");
}
