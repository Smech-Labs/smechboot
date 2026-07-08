//! Initrd backends. Tier 1 (`NoInitrd`) is the trivial one: it always resolves
//! to `None`, which is what makes an entry omit its `initrd` line.

use boot_manager::initrd::{InitrdProvider, NoInitrd};
use boot_manager::Kernel;
use std::path::Path;

#[test]
fn no_initrd_always_resolves_to_none() {
    let mut p = NoInitrd;
    let modules = Path::new("/var/lib/boot-manager/kernels/x/modules");
    for kver in ["7.1.3-stable", "6.18.2-lts-6.18"] {
        let k = Kernel::new(kver, "stable", 1);
        assert!(p.resolve(&k, modules).unwrap().is_none(), "{kver} must resolve to no initrd");
    }
}
