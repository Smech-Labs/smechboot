//! Concrete `KernelSource` over a real `/usr/lib/kernels`-shaped directory.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use boot_manager::store::KernelSource;
use boot_manager::UsrKernelSource;
mod common;
use common::TempDir;

fn write(dir: &Path, name: &str, contents: &str) {
    fs::write(dir.join(name), contents).unwrap();
}

/// Drop a `<kver>.erofs` + `<kver>.meta` pair, as the kernel package would.
fn install(dir: &Path, kver: &str, ktype: &str, release: u64) {
    write(dir, &format!("{kver}.erofs"), "erofs-bytes");
    write(dir, &format!("{kver}.meta"), &format!("type = \"{ktype}\"\nrelease = {release}\n"));
}

#[test]
fn lists_kernels_sorted_with_meta() {
    let td = TempDir::new().unwrap();
    install(td.path(), "7.1.3-stable", "stable", 20260118);
    install(td.path(), "6.18.2-lts-6.18", "lts-6.18", 20251101);

    let ks = UsrKernelSource::new(td.path()).list().unwrap();

    assert_eq!(ks.len(), 2);
    // Sorted by kver for determinism.
    assert_eq!(ks[0].kver, "6.18.2-lts-6.18");
    assert_eq!(ks[0].ktype, "lts-6.18");
    assert_eq!(ks[0].release, 20251101);
    assert!(!ks[0].booted_ok, "source never sets booted_ok; the journal does");
    assert_eq!(ks[1].kver, "7.1.3-stable");
    assert_eq!(ks[1].release, 20260118);
}

#[test]
fn meta_without_image_is_not_a_candidate() {
    let td = TempDir::new().unwrap();
    install(td.path(), "7.1.3-stable", "stable", 1);
    // A sidecar whose image has not landed yet (mid-transaction).
    write(td.path(), "9.9.9-stable.meta", "type=\"stable\"\nrelease=2\n");

    let ks = UsrKernelSource::new(td.path()).list().unwrap();
    assert_eq!(ks.len(), 1);
    assert_eq!(ks[0].kver, "7.1.3-stable");
}

#[test]
fn tips_resolve_default_symlinks() {
    let td = TempDir::new().unwrap();
    install(td.path(), "7.1.3-stable", "stable", 20260118);
    install(td.path(), "6.18.2-lts-6.18", "lts-6.18", 20251101);
    symlink("7.1.3-stable.erofs", td.path().join("default-stable")).unwrap();
    symlink("6.18.2-lts-6.18.erofs", td.path().join("default-lts-6.18")).unwrap();

    let tips = UsrKernelSource::new(td.path()).tips().unwrap();

    assert_eq!(tips.get("stable"), Some(&"7.1.3-stable".to_string()));
    assert_eq!(tips.get("lts-6.18"), Some(&"6.18.2-lts-6.18".to_string()));
}

#[test]
fn tip_to_non_erofs_is_an_error() {
    let td = TempDir::new().unwrap();
    symlink("something.txt", td.path().join("default-broken")).unwrap();
    assert!(UsrKernelSource::new(td.path()).tips().is_err());
}

#[test]
fn artifacts_report_optional_sig_and_devel() {
    let td = TempDir::new().unwrap();
    install(td.path(), "7.1.3-stable", "stable", 1);
    let src = UsrKernelSource::new(td.path());

    let a = src.artifacts("7.1.3-stable").unwrap().unwrap();
    assert!(a.image.ends_with("7.1.3-stable.erofs"));
    assert!(a.signature.is_none());
    assert!(a.devel.is_none());

    write(td.path(), "7.1.3-stable.erofs.sig", "sig");
    write(td.path(), "7.1.3-stable.devel.erofs", "devel");
    let a = src.artifacts("7.1.3-stable").unwrap().unwrap();
    assert!(a.signature.is_some());
    assert!(a.devel.is_some());
}

#[test]
fn artifacts_absent_kernel_is_none() {
    let td = TempDir::new().unwrap();
    assert!(UsrKernelSource::new(td.path()).artifacts("6.18.2-stable").unwrap().is_none());
}

#[test]
fn artifacts_rejects_path_traversal() {
    let td = TempDir::new().unwrap();
    let src = UsrKernelSource::new(td.path());
    assert!(src.artifacts("../evil").is_err());
    assert!(src.artifacts("").is_err());
}

#[test]
fn missing_directory_is_empty_not_an_error() {
    let td = TempDir::new().unwrap();
    let src = UsrKernelSource::new(td.path().join("nonexistent"));
    assert!(src.list().unwrap().is_empty());
    assert!(src.tips().unwrap().is_empty());
}

#[test]
fn malformed_meta_errors() {
    let missing_release = TempDir::new().unwrap();
    write(missing_release.path(), "k-stable.erofs", "x");
    write(missing_release.path(), "k-stable.meta", "type = \"stable\"\n");
    assert!(UsrKernelSource::new(missing_release.path()).list().is_err());

    let bad_release = TempDir::new().unwrap();
    write(bad_release.path(), "k-stable.erofs", "x");
    write(bad_release.path(), "k-stable.meta", "type = \"stable\"\nrelease = notanumber\n");
    assert!(UsrKernelSource::new(bad_release.path()).list().is_err());
}

#[test]
fn meta_tolerates_comments_and_extra_keys() {
    let td = TempDir::new().unwrap();
    write(td.path(), "7.1.3-stable.erofs", "x");
    write(
        td.path(),
        "7.1.3-stable.meta",
        "# vendor sidecar\ntype = \"stable\"\nrelease = 42\nfuture_key = \"ignored\"\n",
    );

    let ks = UsrKernelSource::new(td.path()).list().unwrap();
    assert_eq!(ks.len(), 1);
    assert_eq!(ks[0].ktype, "stable");
    assert_eq!(ks[0].release, 42);
}

/// A sidecar whose name would inject overlay options or BLS lines is not a
/// candidate, and does not stop the real kernels from being listed.
#[test]
fn a_kver_outside_the_allowlist_is_skipped() {
    let td = TempDir::new().unwrap();
    install(td.path(), "7.1.3-stable", "stable", 1);
    install(td.path(), "6.1,upperdir=x", "stable", 2);
    install(td.path(), "6.1\noptions init=sh", "stable", 3);

    let ks = UsrKernelSource::new(td.path()).list().unwrap();

    assert_eq!(ks.iter().map(|k| k.kver.as_str()).collect::<Vec<_>>(), ["7.1.3-stable"]);
}
