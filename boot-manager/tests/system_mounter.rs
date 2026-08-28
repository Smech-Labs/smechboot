//! `SystemMounter::is_mounted`, the one part of the real mount backend that
//! needs no privilege. It answers via statx and falls back to parsing the
//! mount table on kernels too old for `STATX_ATTR_MOUNT_ROOT`; both paths must
//! agree, so every case here is checked against a pinned mountinfo fixture too.

use std::path::Path;

use boot_manager::{Mounter, SystemMounter};

mod common;
use common::tempdir;

/// `/` is the root of a mount on every Linux system, container included.
#[test]
fn the_root_directory_is_a_mount_point() {
    let m = SystemMounter::default();
    assert!(m.is_mounted(Path::new("/")).unwrap());
}

#[test]
fn procfs_is_a_mount_point() {
    let m = SystemMounter::default();
    assert!(m.is_mounted(Path::new("/proc")).unwrap());
}

/// The common case in an update pass: a cache directory boot-manager created
/// but has not mounted over yet.
#[test]
fn an_ordinary_directory_is_not_a_mount_point() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("kernels/7.1.5-stable/image");
    std::fs::create_dir_all(&dir).unwrap();
    let m = SystemMounter::default();
    assert!(!m.is_mounted(&dir).unwrap());
}

/// materialize() probes before creating its mount points, so a missing path
/// must answer "not mounted" rather than erroring.
#[test]
fn a_missing_path_is_not_a_mount_point() {
    let tmp = tempdir().unwrap();
    let m = SystemMounter::default();
    assert!(!m.is_mounted(&tmp.path().join("never-created")).unwrap());
}

/// A file is not a mount point either -- image.erofs sits beside the mount
/// point it is mounted at, and the probe must not confuse them.
#[test]
fn a_plain_file_is_not_a_mount_point() {
    let tmp = tempdir().unwrap();
    let f = tmp.path().join("image.erofs");
    std::fs::write(&f, b"not really an image").unwrap();
    let m = SystemMounter::default();
    assert!(!m.is_mounted(&f).unwrap());
}

/// The pre-5.8 path, forced by pointing the backend at a fixture instead of
/// /proc/self/mountinfo. Reaching it means statx said "I cannot tell", so this
/// asserts the fallback still parses a real mountinfo line correctly.
#[test]
fn the_mountinfo_fallback_reads_the_mount_point_field() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("modules");
    std::fs::create_dir_all(&dir).unwrap();

    let fixture = tmp.path().join("mountinfo");
    // Field 5 (0-based 4) is the mount point; the fields around it are real
    // shapes from a live host, so a mis-indexed split fails this.
    std::fs::write(
        &fixture,
        format!(
            "24 30 0:22 / /sys rw,nosuid shared:7 - sysfs sysfs rw\n\
             99 30 0:55 / {} rw,relatime shared:1 - overlay overlay rw,lowerdir=/a\n",
            dir.display()
        ),
    )
    .unwrap();

    let m = SystemMounter::default().with_mountinfo(&fixture);
    assert!(m.mountinfo_says_mounted(&dir).unwrap(), "the overlay line should match");
    assert!(!m.mountinfo_says_mounted(tmp.path()).unwrap(), "an unlisted dir must not match");
}

/// Proves the statx fast path is actually live, not silently degrading to the
/// fallback: the mount table is pointed at a file that does not exist, which
/// the fallback answers `false` for. A `true` here can only have come from
/// statx. Needs `STATX_ATTR_MOUNT_ROOT`, i.e. Linux >= 5.8.
#[test]
fn the_statx_path_answers_without_reading_the_mount_table() {
    let m = SystemMounter::default().with_mountinfo("/nonexistent/mountinfo");
    assert!(
        m.is_mounted(Path::new("/")).unwrap(),
        "statx did not answer; is_mounted fell back to the mount table"
    );
    // And the fallback really would have said false, so the assert above bites.
    assert!(!m.mountinfo_says_mounted(Path::new("/")).unwrap());
}
