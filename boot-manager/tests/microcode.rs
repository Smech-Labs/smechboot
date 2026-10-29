//! The early-microcode layer: the cpio the kernel's loaders read, and the
//! wrapper that puts it in front of every tier's initrd.

use std::fs;
use std::path::Path;

use boot_manager::host_initrd::{HostInitrd, MemoryGenerator};
use boot_manager::initrd::{InitrdProvider, NoInitrd};
use boot_manager::microcode::{early_cpio, Microcode};
use boot_manager::Kernel;
mod common;
use common::TempDir;

fn kernel() -> Kernel {
    Kernel::new("7.1.3-stable", "stable", 4)
}

/// `(name, mode, data)` for each entry of a newc archive, up to its trailer.
fn entries(cpio: &[u8]) -> Vec<(String, u32, Vec<u8>)> {
    let hex = |b: &[u8]| u32::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap();
    let align = |n: usize| (n + 3) & !3;
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let h = &cpio[at..at + 110];
        assert_eq!(&h[..6], b"070701");
        let mode = hex(&h[14..22]);
        let size = hex(&h[54..62]) as usize;
        let namesize = hex(&h[94..102]) as usize;
        let name = std::str::from_utf8(&cpio[at + 110..at + 110 + namesize - 1]).unwrap().to_string();
        let data_at = align(at + 110 + namesize);
        at = align(data_at + size);
        if name == "TRAILER!!!" {
            assert_eq!(at, cpio.len(), "nothing after the trailer");
            return out;
        }
        out.push((name, mode, cpio[data_at..data_at + size].to_vec()));
    }
}

fn data<'a>(e: &'a [(String, u32, Vec<u8>)], name: &str) -> Option<&'a [u8]> {
    e.iter().find(|(n, _, _)| n == name).map(|(_, _, d)| d.as_slice())
}

fn sysroot_with(intel: &[(&str, &[u8])], amd: &[(&str, &[u8])]) -> TempDir {
    let root = TempDir::new().unwrap();
    for (dir, files) in [("intel-ucode", intel), ("amd-ucode", amd)] {
        let d = root.path().join("usr/lib/firmware").join(dir);
        fs::create_dir_all(&d).unwrap();
        for (name, bytes) in files {
            fs::write(d.join(name), bytes).unwrap();
        }
    }
    root
}

fn firmware(root: &TempDir) -> std::path::PathBuf {
    root.path().join("usr/lib/firmware")
}

#[test]
fn no_images_means_no_cpio() {
    let empty = TempDir::new().unwrap();
    assert!(early_cpio(&empty.path().join("absent")).unwrap().is_none());
    let root = sysroot_with(&[("README", b"x")], &[("microcode_amd.bin.asc", b"sig")]);
    assert!(early_cpio(&firmware(&root)).unwrap().is_none(), "neither file is an image");
}

#[test]
fn each_vendor_file_is_its_images_concatenated_in_name_order() {
    let root = sysroot_with(
        &[("06-9e-09", b"B"), ("06-8e-0a", b"A"), ("README", b"no"), ("06-9e-0a.bak", b"no")],
        &[("microcode_amd_fam17h.bin", b"D"), ("microcode_amd.bin", b"C"), ("microcode_amd.bin.asc", b"no")],
    );
    let cpio = early_cpio(&firmware(&root)).unwrap().unwrap();
    let e = entries(&cpio);
    assert_eq!(data(&e, "kernel/x86/microcode/GenuineIntel.bin"), Some(&b"AB"[..]));
    assert_eq!(data(&e, "kernel/x86/microcode/AuthenticAMD.bin"), Some(&b"CD"[..]));
    let dirs: Vec<_> = e.iter().filter(|(_, m, _)| m & 0o040000 != 0).map(|(n, _, _)| n.as_str()).collect();
    assert_eq!(dirs, ["kernel", "kernel/x86", "kernel/x86/microcode"]);
}

#[test]
fn a_vendor_without_images_gets_no_file() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let e = entries(&early_cpio(&firmware(&root)).unwrap().unwrap());
    assert!(data(&e, "kernel/x86/microcode/AuthenticAMD.bin").is_none());
    assert_eq!(data(&e, "kernel/x86/microcode/GenuineIntel.bin"), Some(&b"A"[..]));
}

#[test]
fn the_cpio_is_deterministic() {
    let a = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let b = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    assert_eq!(early_cpio(&firmware(&a)).unwrap(), early_cpio(&firmware(&b)).unwrap());
}

#[test]
fn the_none_tier_boots_the_microcode_cpio_alone() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let mut p = Microcode::new(NoInitrd, state.path(), root.path());
    let art = p.resolve(&kernel(), Path::new("/x")).unwrap().expect("an initrd now");
    assert_eq!(fs::read(&art.path).unwrap(), early_cpio(&firmware(&root)).unwrap().unwrap());
    assert!(art.path.starts_with(state.path().join("initrds/7.1.3-stable/ucode")));
}

#[test]
fn the_microcode_goes_in_front_of_a_generated_initrd() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let template = ["mk", "{kver}", "{output}"].iter().map(|s| s.to_string()).collect();
    let host = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let mut p = Microcode::new(host, state.path(), root.path());

    let art = p.resolve(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    let mut want = early_cpio(&firmware(&root)).unwrap().unwrap();
    want.extend_from_slice(b"INITRD");
    assert_eq!(fs::read(&art.path).unwrap(), want);

    let again = p.resolve(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    assert_eq!((&again.path, &again.key), (&art.path, &art.key), "a second pass is a cache hit");
    assert!(art.fresh && !again.fresh);
    assert_eq!(p.inner().generator().calls.len(), 1, "and does not regenerate");
    let kdir = state.path().join("initrds/7.1.3-stable");
    assert_eq!(kdir.read_dir().unwrap().count(), 2, "the tier's own image and ucode/ both survive");
}

/// F1 of the 2026-10-27 boot-manager review: `<state>/initrds/<kver>` was
/// never removed, so every kernel ever installed left its images behind.
#[test]
fn retain_drops_every_kernel_not_kept_and_nothing_else() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let template = ["mk", "{kver}", "{output}"].iter().map(|s| s.to_string()).collect();
    let host = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let mut p = Microcode::new(host, state.path(), root.path());
    let kept = Kernel::new("7.1.4-stable", "stable", 2);
    p.resolve(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    p.resolve(&kept, Path::new("/x/modules")).unwrap().unwrap();
    let initrds = state.path().join("initrds");
    fs::create_dir_all(initrds.join("7.0.9-stable/ucode")).unwrap();
    fs::write(initrds.join("README"), b"not a kernel").unwrap();
    std::os::unix::fs::symlink(state.path(), initrds.join("7.0.8-stable")).unwrap();

    p.retain(&["7.1.4-stable".to_string()].into()).unwrap();
    let mut left: Vec<String> =
        fs::read_dir(&initrds).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["7.0.8-stable", "7.1.4-stable", "README"], "reaped and orphan gone, the rest untouched");
    assert!(state.path().join("initrds").is_dir(), "the symlink was not followed");
}

#[test]
fn a_microcode_update_changes_the_key_and_reaps_the_old_image() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let resolve = || {
        Microcode::new(NoInitrd, state.path(), root.path()).resolve(&kernel(), Path::new("/x")).unwrap().unwrap()
    };
    let old = resolve();

    fs::write(firmware(&root).join("intel-ucode/06-8e-0a"), b"A2").unwrap();
    let new = resolve();
    assert_ne!(new.key, old.key, "the ESP recopies on a key change");
    assert!(!old.path.exists(), "the superseded image is reaped");
    assert!(new.path.exists());
}

#[test]
fn no_images_pass_the_tier_through() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let mut p = Microcode::new(NoInitrd, state.path(), root.path());
    assert!(p.resolve(&kernel(), Path::new("/x")).unwrap().is_none());
}

#[test]
fn disabled_passes_the_tier_through() {
    let mut p = Microcode::disabled(NoInitrd);
    assert!(p.resolve(&kernel(), Path::new("/x")).unwrap().is_none());
}

/// Regenerating rebuilds the tier's image under its unchanged key, so the
/// cached combination would still hold the old bytes: it is rebuilt too.
#[test]
fn regenerating_the_tier_rebuilds_the_combined_image() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let template = ["mk", "{kver}", "{output}"].iter().map(|s| s.to_string()).collect();
    let host = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let mut p = Microcode::new(host, state.path(), root.path());

    let art = p.resolve(&kernel(), Path::new("/x/modules")).unwrap().unwrap();
    fs::write(&art.path, b"STALE").unwrap();
    let rebuilt = p.regenerate(&kernel(), Path::new("/x/modules")).unwrap().unwrap();

    assert_eq!(p.inner().generator().calls.len(), 2);
    assert_eq!((&rebuilt.path, &rebuilt.key), (&art.path, &art.key));
    assert!(rebuilt.fresh, "the ESP has to recopy it");
    let mut want = early_cpio(&firmware(&root)).unwrap().unwrap();
    want.extend_from_slice(b"INITRD");
    assert_eq!(fs::read(&rebuilt.path).unwrap(), want);
}

/// With no tier to rebuild there is nothing new: the cpio is keyed by its
/// own bytes.
#[test]
fn regenerating_the_none_tier_is_a_cache_hit() {
    let root = sysroot_with(&[("06-8e-0a", b"A")], &[]);
    let state = TempDir::new().unwrap();
    let mut p = Microcode::new(NoInitrd, state.path(), root.path());
    p.resolve(&kernel(), Path::new("/x")).unwrap().unwrap();
    assert!(!p.regenerate(&kernel(), Path::new("/x")).unwrap().unwrap().fresh);
}
