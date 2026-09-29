//! `/var` kernel cache: the concrete [`KernelCache`] backend.
//!
//! `/usr` is a read-only source reaped by upgrades, so boot-manager copies each
//! kept kernel's image OUT into its own durable cache under
//! `<state>/kernels/<kver>/` and reaps THAT, never `/usr`. Per kver:
//!
//! ```text
//! <state>/kernels/<kver>/image.erofs   the copied-out signed image
//! <state>/kernels/<kver>/devel.erofs   optional copied-out build tree
//! <state>/kernels/<kver>/meta          persisted type+release (so list needs no /usr)
//! <state>/kernels/<kver>/image/        erofs mount (RO): vmlinuz, config, lib/modules/<kver>/
//! <state>/kernels/<kver>/upper/        overlay upper -- where DKMS/custom modules land
//! <state>/kernels/<kver>/work/         overlay workdir
//! <state>/kernels/<kver>/volatile/     tmpfs holding upper/ and work/ instead, where
//!                                      <kver>/ is itself on overlayfs (a live root)
//! <state>/kernels/<kver>/modules/      overlay mount -> bind onto /lib/modules/<kver>
//! <state>/kernels/<kver>/tree/lib/modules/<kver>
//!                                      symlink to ../../../modules: the same tree
//!                                      at a path an initrd generator accepts
//! ```
//!
//! `materialize` mounts the image read-only, then stacks a writable overlay over
//! its `lib/modules/<kver>` so the base modules stay signed and immutable while
//! locally-built ones live in the upper. Mounting is privileged and external, so
//! it sits behind the [`Mounter`] seam: [`SystemMounter`] on real hardware,
//! [`MemoryMounter`] for tests and dry runs. Everything else -- copy-out,
//! metadata, layout, reaping -- is plain filesystem work.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::InitrdTier;
use crate::fsops;
use crate::kernel::{self, Kernel};
use crate::meta;
use crate::store::{KernelArtifacts, KernelCache};
use crate::vlog;
use crate::Error;

/// Where `vmlinuz` sits inside a kernel image (see
/// `docs/KERNEL-PACKAGE-CONTRACT.md`). The cache path and the compose-time
/// extractor must name the same file, so they share this.
const IMAGE_VMLINUZ: &str = "vmlinuz";

/// The privileged mount operations, factored out so the cache itself is pure
/// filesystem logic. A target is identified by its mount-point path.
pub trait Mounter {
    /// Mount an erofs image read-only at `target` (loop-backed; it is a file).
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error>;
    /// Stack a writable overlay (`lower` read-only, `upper`/`work` writable) at `target`.
    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error>;
    /// Bind an already-mounted directory into a second place. Used to serve
    /// the cache's merged module tree at the `/lib/modules/<kver>` that
    /// modprobe, depmod and the kernel's own request_module path look at.
    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error>;
    /// Unmount whatever is at `target`. Callers guard with [`Self::is_mounted`].
    fn unmount(&mut self, target: &Path) -> Result<(), Error>;
    /// Whether something is currently mounted at `target` -- the idempotency check.
    fn is_mounted(&self, target: &Path) -> Result<bool, Error>;
    /// Whether `dir` can hold an overlay's upper and work dirs. overlayfs
    /// refuses both on another overlay, which is what a live root is.
    fn upper_supported(&self, _dir: &Path) -> Result<bool, Error> {
        Ok(true)
    }
    /// Mount an empty tmpfs at `target`, for an upper [`Self::upper_supported`]
    /// refused a place on disk.
    fn mount_tmpfs(&mut self, target: &Path) -> Result<(), Error> {
        Err(Error::Store(format!("this backend cannot mount a tmpfs at {}", target.display())))
    }
    /// Image mount points this backend read `vmlinuz` out of because the real
    /// mount failed. Empty for every backend but [`FallbackMounter`].
    fn fallbacks(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

pub struct VarKernelCache<M: Mounter> {
    dir: PathBuf,
    mounter: M,
}

impl<M: Mounter> VarKernelCache<M> {
    /// Cache under `state_dir/kernels` (e.g. `/var/lib/boot-manager/kernels`),
    /// mounting through `mounter`.
    pub fn new(state_dir: impl Into<PathBuf>, mounter: M) -> Self {
        VarKernelCache { dir: state_dir.into().join("kernels"), mounter }
    }

    /// The mount backend, for inspection in tests and dry runs.
    pub fn mounter(&self) -> &M {
        &self.mounter
    }

    /// Kept kernels whose image could not be mounted and had `vmlinuz` read out
    /// instead: bootable, but with no module tree until they are running.
    pub fn extracted_kvers(&self) -> Vec<String> {
        self.mounter
            .fallbacks()
            .iter()
            .filter_map(|t| t.parent()?.file_name()?.to_str().map(str::to_string))
            .collect()
    }

    fn kdir(&self, kver: &str) -> PathBuf {
        self.dir.join(kver)
    }
    fn image_erofs(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("image.erofs")
    }
    fn devel_erofs(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("devel.erofs")
    }
    fn meta_file(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("meta")
    }
    fn image_mnt(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("image")
    }
    fn upper(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("upper")
    }
    fn work(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("work")
    }
    fn volatile(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("volatile")
    }
    fn modules_mnt(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("modules")
    }
    /// Relative, so it resolves the same under a compose-time sysroot and on
    /// the booted system.
    fn kmoddir_link(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("tree/lib/modules").join(kver)
    }
    /// The base module tree inside the mounted image -- the overlay's lower dir.
    fn lower_modules(&self, kver: &str) -> PathBuf {
        self.image_mnt(kver).join("lib/modules").join(kver)
    }

    fn unmount_if_mounted(&mut self, target: &Path) -> Result<(), Error> {
        if self.mounter.is_mounted(target)? {
            vlog!("umount {}", target.display());
            self.mounter.unmount(target)?;
        }
        Ok(())
    }

    /// The overlay's upper and work dirs, created: on disk beside the image,
    /// or on a tmpfs at `volatile/` where the cache dir is itself an overlay.
    fn writable_dirs(&mut self, kver: &str) -> Result<(PathBuf, PathBuf), Error> {
        let (upper, work) = if self.mounter.upper_supported(&self.kdir(kver))? {
            (self.upper(kver), self.work(kver))
        } else {
            let volatile = self.volatile(kver);
            mkdir_p(&volatile)?;
            if !self.mounter.is_mounted(&volatile)? {
                vlog!("materialize {kver}: cache is on overlayfs, upper on tmpfs {}", volatile.display());
                self.mounter.mount_tmpfs(&volatile)?;
            }
            (volatile.join("upper"), volatile.join("work"))
        };
        mkdir_p(&upper)?;
        mkdir_p(&work)?;
        Ok((upper, work))
    }
}

impl<M: Mounter> KernelCache for VarKernelCache<M> {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        let mut out = Vec::new();
        for entry in fsops::read_dir_or_empty(&self.dir).map_err(Error::Store)? {
            let name = entry.file_name();
            let Some(kver) = name.to_str() else { continue };
            if let Err(e) = kernel::valid_kver(kver) {
                eprintln!("warning: skipping {}: {e}", entry.path().display());
                continue;
            }
            // A cache entry counts only once its bytes and metadata are both
            // present -- guards against a half-imported or half-reaped dir. The
            // meta read below is the other half of that check.
            if !self.image_erofs(kver).exists() {
                continue;
            }
            let Some((ktype, release)) = meta::read(&self.meta_file(kver)).map_err(Error::Store)? else {
                continue;
            };
            out.push(Kernel::new(kver, ktype, release));
        }
        out.sort_by(|a, b| a.kver.cmp(&b.kver));
        Ok(out)
    }

    fn import(&mut self, kernel: &Kernel, from: &KernelArtifacts) -> Result<(), Error> {
        let kver = &kernel.kver;
        valid_kver(kver)?;
        mkdir_p(&self.kdir(kver))?;

        fsops::copy_if_absent(&from.image, &self.image_erofs(kver)).map_err(Error::Store)?;
        if let Some(devel) = &from.devel {
            fsops::copy_if_absent(devel, &self.devel_erofs(kver)).map_err(Error::Store)?;
        }
        // Persist metadata so list()/reap work without /usr, which an upgrade
        // may already have reaped.
        fsops::write_if_changed(&self.meta_file(kver), meta::render(&kernel.ktype, kernel.release).as_bytes())
            .map_err(Error::Store)
    }

    fn materialize(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        let image = self.image_erofs(kver);
        if !image.exists() {
            return Err(Error::Store(format!("{kver} is not imported; cannot materialize")));
        }
        let image_mnt = self.image_mnt(kver);
        let modules_mnt = self.modules_mnt(kver);
        for d in [&image_mnt, &modules_mnt] {
            mkdir_p(d)?;
        }

        if !self.mounter.is_mounted(&image_mnt)? {
            vlog!("materialize {kver}: image -> {}", image_mnt.display());
            self.mounter.mount_erofs(&image, &image_mnt)?;
        } else {
            vlog!("materialize {kver}: image already at {}", image_mnt.display());
        }
        if !self.mounter.is_mounted(&modules_mnt)? {
            let (upper, work) = self.writable_dirs(kver)?;
            vlog!("materialize {kver}: overlay -> {}", modules_mnt.display());
            self.mounter.mount_overlay(&self.lower_modules(kver), &upper, &work, &modules_mnt)?;
        } else {
            vlog!("materialize {kver}: overlay already at {}", modules_mnt.display());
        }
        link_kmoddir(&self.kmoddir_link(kver))
    }

    fn evict(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        // Tear down top-down: the overlay's lower lives inside the image mount,
        // so the overlay must go before the image.
        self.unmount_if_mounted(&self.modules_mnt(kver))?;
        self.unmount_if_mounted(&self.volatile(kver))?;
        self.unmount_if_mounted(&self.image_mnt(kver))?;
        let kdir = self.kdir(kver);
        vlog!("rm -r {}", kdir.display());
        fsops::remove_dir_idem(&kdir).map_err(Error::Store)
    }

    fn vmlinuz(&self, kver: &str) -> Result<PathBuf, Error> {
        valid_kver(kver)?;
        Ok(self.image_mnt(kver).join(IMAGE_VMLINUZ))
    }

    fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error> {
        valid_kver(kver)?;
        Ok(self.modules_mnt(kver))
    }

    fn kmoddir(&self, kver: &str) -> Result<PathBuf, Error> {
        valid_kver(kver)?;
        Ok(self.kmoddir_link(kver))
    }
}

// --- real mount backend -----------------------------------------------------

/// [`Mounter`] via `mount(8)`/`umount(8)`. Mounting requires privilege and a
/// live kernel, so only the read-only `is_mounted` probe is unit-tested.
///
/// That probe asks the kernel with one `statx` and falls back to parsing
/// `/proc/self/mountinfo` on kernels that cannot answer (see
/// [`statx_mount_root`]). The mount table is regenerated by procfs on every
/// read, and `materialize`/`evict` probe twice per kernel, so the fallback cost
/// scales with the host's total mount count rather than with ours.
#[derive(Debug, Clone)]
pub struct SystemMounter {
    mountinfo: PathBuf,
}

impl Default for SystemMounter {
    fn default() -> Self {
        SystemMounter { mountinfo: PathBuf::from("/proc/self/mountinfo") }
    }
}

impl SystemMounter {
    /// Read the mount table from `path` instead of `/proc/self/mountinfo`, so
    /// the fallback can be driven from a fixture.
    pub fn with_mountinfo(mut self, path: impl Into<PathBuf>) -> Self {
        self.mountinfo = path.into();
        self
    }
}

impl Mounter for SystemMounter {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        run(Command::new("mount").arg("-t").arg("erofs").arg("-o").arg("ro,loop").arg(image).arg(target))
    }

    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error> {
        let opts = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower.display(),
            upper.display(),
            work.display()
        );
        run(Command::new("mount").arg("-t").arg("overlay").arg("overlay").arg("-o").arg(opts).arg(target))
    }

    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        run(Command::new("mount").arg("--bind").arg(source).arg(target))
    }

    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        run(Command::new("umount").arg(target))
    }

    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        match statx_mount_root(target)? {
            Some(answer) => Ok(answer),
            None => self.mountinfo_says_mounted(target),
        }
    }

    fn upper_supported(&self, dir: &Path) -> Result<bool, Error> {
        let st = rustix::fs::statfs(dir).map_err(|e| Error::Store(format!("statfs {}: {e}", dir.display())))?;
        Ok(st.f_type as u64 != OVERLAYFS_SUPER_MAGIC)
    }

    fn mount_tmpfs(&mut self, target: &Path) -> Result<(), Error> {
        run(Command::new("mount").arg("-t").arg("tmpfs").arg("-o").arg("mode=0755").arg("tmpfs").arg(target))
    }
}

/// `f_type` of an overlayfs mount, from `linux/magic.h`.
const OVERLAYFS_SUPER_MAGIC: u64 = 0x794c_7630;

/// Ask the kernel directly whether `target` is the root of a mount.
///
/// `None` means it could not answer -- statx predates 4.11, and
/// `STATX_ATTR_MOUNT_ROOT` predates 5.8, so the attribute is meaningful only
/// when the returned mask advertises it. The caller then falls back to reading
/// the mount table.
///
/// Symlinks are followed (no `SYMLINK_NOFOLLOW`) so this and the fallback answer
/// identically for every input: the mountinfo path canonicalizes first, and a
/// probe whose result depended on the kernel version would be worse than either.
fn statx_mount_root(target: &Path) -> Result<Option<bool>, Error> {
    match rustix::fs::statx(
        rustix::fs::CWD,
        target,
        rustix::fs::AtFlags::NO_AUTOMOUNT,
        rustix::fs::StatxFlags::empty(),
    ) {
        Ok(r) => {
            let known = r.stx_attributes_mask.contains(rustix::fs::StatxAttributes::MOUNT_ROOT);
            Ok(known.then(|| r.stx_attributes.contains(rustix::fs::StatxAttributes::MOUNT_ROOT)))
        }
        // A not-yet-created mountpoint is trivially not mounted.
        Err(rustix::io::Errno::NOENT) => Ok(Some(false)),
        Err(rustix::io::Errno::NOSYS) => Ok(None),
        Err(e) => Err(Error::Store(format!("statx {}: {e}", target.display()))),
    }
}

impl SystemMounter {
    /// Pre-5.8 fallback: scan the mount table for `target` as a mount point.
    ///
    /// This is why the statx path is worth having beyond its cost -- procfs
    /// escapes a mount point's spaces as `\040`, which the field split below
    /// does not undo. Every path boot-manager generates is space-free, but
    /// `--state` is operator-supplied, and the kernel needs no such assumption.
    ///
    /// Public so it stays under test: on any kernel a developer or CI actually
    /// runs, [`Mounter::is_mounted`] answers via statx and never reaches here.
    pub fn mountinfo_says_mounted(&self, target: &Path) -> Result<bool, Error> {
        let want = match fs::canonicalize(target) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::Store(format!("canonicalize {}: {e}", target.display()))),
        };
        let info = match fs::read_to_string(&self.mountinfo) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::Store(format!("read {}: {e}", self.mountinfo.display()))),
        };
        // mountinfo field 5 (0-based index 4) is the mount point.
        Ok(info.lines().any(|l| l.split_whitespace().nth(4).is_some_and(|mp| Path::new(mp) == want)))
    }
}

fn run(cmd: &mut Command) -> Result<(), Error> {
    vlog!("exec {}", cmdline(cmd));
    let status = cmd.status().map_err(|e| Error::Store(format!("spawn {:?}: {e}", cmd.get_program())))?;
    if !status.success() {
        return Err(Error::Store(format!("{:?} failed: {status}", cmd.get_program())));
    }
    Ok(())
}

/// The argv as a shell-ish one-liner, for trace. Not quoted for re-execution --
/// these argvs hold paths we generated, which carry no spaces.
fn cmdline(cmd: &Command) -> String {
    let mut out = cmd.get_program().to_string_lossy().into_owned();
    for arg in cmd.get_args() {
        out.push(' ');
        out.push_str(&arg.to_string_lossy());
    }
    out
}

// --- compose-time extract backend -------------------------------------------

/// [`Mounter`] for a build-time `update`, where mounting is unavailable.
///
/// An image builder composes a root filesystem as an unprivileged user (urlinux
/// runs its composer inside a user namespace), and `mount -t erofs -o loop`
/// needs real privilege: loop devices and erofs are not among the filesystem
/// types a user namespace may mount. So the compose pass reads what it needs
/// OUT of the image with `fsck.erofs --extract` instead. `docs/DESIGN.md`
/// section 9 anticipates exactly this ("reading `vmlinuz` out of an image may
/// need an unprivileged erofs extractor rather than a mount").
///
/// **By default this materializes less than a mount does, deliberately.** It
/// extracts `vmlinuz` and nothing else, because that is all the ESP write
/// consumes; a full extraction would unpack the entire depmod'd module tree into
/// the image being built, duplicating -- uncompressed -- the `image.erofs`
/// sitting beside it. The module overlay is not assembled at all: there is no
/// running kernel to serve modules to, and `mount-modules` establishes the real
/// mount on the first boot.
///
/// The consequence is that a compose-time `update` promises a *bootable menu*,
/// not a fully resident cache. That is the correct division: the entry points
/// at a kernel whose bytes are on the ESP, and the cache completes itself when
/// the system first runs. Do not use this backend on a live system, except as
/// the fallback half of [`FallbackMounter`].
///
/// [`ExtractMounter::with_modules`] is the exception, for an initrd tier that
/// reads modules: the module tree is extracted into the overlay's mount point
/// so a generator finds a real tree there, and removed again when the backend
/// is dropped -- the extraction stands in for a mount, so it goes away like
/// one, instead of shadowing the real overlay on the first boot.
/// Not `Clone`: a copy's drop would remove module trees the original still
/// serves.
#[derive(Debug)]
pub struct ExtractMounter {
    extractor: PathBuf,
    modules: bool,
    /// Image mount points extracted this run, and the image each came from --
    /// what `mount_overlay` reads the module tree out of.
    images: BTreeMap<PathBuf, PathBuf>,
    /// Overlay mount points a module tree was extracted into this run.
    trees: BTreeSet<PathBuf>,
}

impl Default for ExtractMounter {
    fn default() -> Self {
        ExtractMounter {
            extractor: PathBuf::from("fsck.erofs"),
            modules: false,
            images: BTreeMap::new(),
            trees: BTreeSet::new(),
        }
    }
}

impl ExtractMounter {
    /// Override the extractor binary (erofs-utils' `fsck.erofs`).
    pub fn with_extractor(mut self, path: impl Into<PathBuf>) -> Self {
        self.extractor = path.into();
        self
    }

    /// Also extract each kernel's module tree, for the length of this backend's
    /// life. See the type docs.
    pub fn with_modules(mut self) -> Self {
        self.modules = true;
        self
    }

    fn extract(&self, image: &Path, inner: &Path, out: &Path) -> Result<(), Error> {
        // With --path naming a single file, --extract is the output FILE; naming
        // a directory, it is the directory the contents are unpacked into.
        run(Command::new(&self.extractor)
            .arg(format!("--extract={}", out.display()))
            .arg(format!("--path={}", Path::new("/").join(inner).display()))
            .arg("--overwrite")
            .arg("--no-preserve-owner")
            .arg(image))
    }
}

impl Mounter for ExtractMounter {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        // Staged and renamed: is_mounted trusts a vmlinuz that exists.
        let vmlinuz = target.join(IMAGE_VMLINUZ);
        let tmp = crate::atomic::staging_path(&vmlinuz, false)
            .map_err(|e| Error::Store(format!("stage {}: {e}", vmlinuz.display())))?;
        let extracted = self.extract(image, Path::new(IMAGE_VMLINUZ), &tmp).and_then(|()| {
            if !tmp.exists() {
                return Err(Error::Store(format!(
                    "{} extracted no vmlinuz from {}",
                    self.extractor.display(),
                    image.display()
                )));
            }
            crate::atomic::publish(&tmp, &vmlinuz)
                .map_err(|e| Error::Store(format!("publish {}: {e}", vmlinuz.display())))
        });
        if extracted.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        extracted?;
        self.images.insert(target.to_path_buf(), image.to_path_buf());
        Ok(())
    }

    /// Without [`ExtractMounter::with_modules`] no lower tree was extracted, so
    /// there is nothing to stack: the mount point is created so `modules_dir()`
    /// resolves to a real path, and it stays empty. With it, the module tree is
    /// read out of the image into the mount point; `upper` and `work` go unused,
    /// since nothing is built against the tree offline.
    fn mount_overlay(&mut self, lower: &Path, _upper: &Path, _work: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        if !self.modules {
            return Ok(());
        }
        let (image_mnt, image) = self
            .images
            .iter()
            .find(|(mnt, _)| lower.starts_with(mnt))
            .ok_or_else(|| {
                Error::Store(format!("no image was extracted beneath {}; cannot read modules", lower.display()))
            })?;
        let inner = lower.strip_prefix(image_mnt).expect("found by starts_with").to_path_buf();
        let image = image.clone();
        vlog!("extract modules {} -> {}", inner.display(), target.display());
        // Recorded before extracting, so a partial tree is cleaned up too.
        self.trees.insert(target.to_path_buf());
        self.extract(&image, &inner, target)
    }

    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        Err(Error::Store(format!(
            "compose-time backend cannot bind {} onto {}: serving modules needs a running system",
            source.display(),
            target.display()
        )))
    }

    /// Nothing was mounted, so there is nothing to release. The extracted bytes
    /// are ordinary files; `evict` removes them with the rest of the cache dir.
    fn unmount(&mut self, _target: &Path) -> Result<(), Error> {
        Ok(())
    }

    /// "Already materialized", which for this backend means the extraction
    /// already happened -- what makes a repeated compose pass a no-op.
    ///
    /// With modules, only what this run extracted counts: an earlier run's
    /// module tree was removed on drop, and `mount_overlay` needs the image
    /// `mount_erofs` records, so both are redone.
    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        if self.modules {
            return Ok(self.images.contains_key(target) || self.trees.contains(target));
        }
        Ok(target.join(IMAGE_VMLINUZ).exists())
    }
}

impl Drop for ExtractMounter {
    fn drop(&mut self) {
        for tree in &self.trees {
            vlog!("rm -r extracted modules {}", tree.display());
            let emptied = fsops::remove_dir_idem(tree).and_then(|()| fsops::mkdir_p(tree));
            if let Err(e) = emptied {
                eprintln!("warning: cannot remove extracted module tree: {e}");
            }
        }
    }
}

// --- live fallback backend --------------------------------------------------

/// [`Mounter`] for a live `update` whose running kernel may not be able to read
/// every image it keeps.
///
/// An image packed with a compressor the running kernel was built without -- a
/// zstd kernel image arriving on a host still running a kernel that lacks
/// `EROFS_FS_ZIP_ZSTD` -- fails to loop-mount. Left there, that aborts the whole
/// pass, the new kernel never reaches the menu, and the host is stranded on a
/// kernel that can never read the image it needs. So a refused mount falls back
/// to [`ExtractMounter`]: `fsck.erofs` carries its own decompressors and reads
/// `vmlinuz` out, and no overlay is stacked over the module tree that was never
/// read. The entry is bootable, and `mount-modules` mounts the image for real
/// once that kernel is the one running.
///
/// `is_mounted` answers from the primary alone, so every later pass retries the
/// real mount and the cache completes itself as soon as the running kernel can
/// read the image. Only sound with an initrd tier that reads no modules; see
/// [`MounterBackend::live`].
#[derive(Debug)]
pub struct FallbackMounter<P: Mounter> {
    primary: P,
    extract: ExtractMounter,
    extracted: BTreeSet<PathBuf>,
}

impl<P: Mounter> FallbackMounter<P> {
    pub fn new(primary: P, extract: ExtractMounter) -> Self {
        FallbackMounter { primary, extract, extracted: BTreeSet::new() }
    }

    /// The backend tried first, for inspection in tests.
    pub fn primary(&self) -> &P {
        &self.primary
    }
}

impl<P: Mounter> Mounter for FallbackMounter<P> {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        let refused = match self.primary.mount_erofs(image, target) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        vlog!("mount of {} failed ({refused}); reading vmlinuz out instead", image.display());
        self.extract
            .mount_erofs(image, target)
            .map_err(|e| Error::Store(format!("{refused}; extracting vmlinuz instead also failed: {e}")))?;
        self.extracted.insert(target.to_path_buf());
        Ok(())
    }

    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error> {
        if self.extracted.iter().any(|t| lower.starts_with(t)) {
            return self.extract.mount_overlay(lower, upper, work, target);
        }
        self.primary.mount_overlay(lower, upper, work, target)
    }

    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        self.primary.bind(source, target)
    }

    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        self.primary.unmount(target)
    }

    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        self.primary.is_mounted(target)
    }

    fn upper_supported(&self, dir: &Path) -> Result<bool, Error> {
        self.primary.upper_supported(dir)
    }

    fn mount_tmpfs(&mut self, target: &Path) -> Result<(), Error> {
        self.primary.mount_tmpfs(target)
    }

    fn fallbacks(&self) -> Vec<PathBuf> {
        self.extracted.iter().cloned().collect()
    }
}

// --- backend selection ------------------------------------------------------

/// The [`Mounter`] an `update` pass runs with, chosen once at startup so the
/// manager stays a single concrete type.
#[derive(Debug)]
pub enum MounterBackend {
    System(SystemMounter),
    Extract(ExtractMounter),
    Fallback(FallbackMounter<SystemMounter>),
}

impl MounterBackend {
    /// The backend for a live `update`. The extraction fallback is taken only
    /// when the initrd tier reads no modules: a generator handed the empty tree
    /// of a kernel that was read out rather than mounted would build an initrd
    /// with no drivers in it, and the entry would point at it.
    pub fn live(tier: InitrdTier) -> Self {
        if tier.reads_modules() {
            MounterBackend::System(SystemMounter::default())
        } else {
            MounterBackend::Fallback(FallbackMounter::new(SystemMounter::default(), ExtractMounter::default()))
        }
    }

    /// The backend for the compose-time pass: read out of the image, never
    /// mount. The module tree is read out too when the initrd tier reads it,
    /// so a generator is not handed an empty directory to build from.
    pub fn offline(tier: InitrdTier) -> Self {
        let extract = ExtractMounter::default();
        MounterBackend::Extract(if tier.reads_modules() { extract.with_modules() } else { extract })
    }
}

impl Mounter for MounterBackend {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.mount_erofs(image, target),
            MounterBackend::Extract(m) => m.mount_erofs(image, target),
            MounterBackend::Fallback(m) => m.mount_erofs(image, target),
        }
    }
    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.mount_overlay(lower, upper, work, target),
            MounterBackend::Extract(m) => m.mount_overlay(lower, upper, work, target),
            MounterBackend::Fallback(m) => m.mount_overlay(lower, upper, work, target),
        }
    }
    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.bind(source, target),
            MounterBackend::Extract(m) => m.bind(source, target),
            MounterBackend::Fallback(m) => m.bind(source, target),
        }
    }
    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.unmount(target),
            MounterBackend::Extract(m) => m.unmount(target),
            MounterBackend::Fallback(m) => m.unmount(target),
        }
    }
    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        match self {
            MounterBackend::System(m) => m.is_mounted(target),
            MounterBackend::Extract(m) => m.is_mounted(target),
            MounterBackend::Fallback(m) => m.is_mounted(target),
        }
    }
    fn upper_supported(&self, dir: &Path) -> Result<bool, Error> {
        match self {
            MounterBackend::System(m) => m.upper_supported(dir),
            MounterBackend::Extract(m) => m.upper_supported(dir),
            MounterBackend::Fallback(m) => m.upper_supported(dir),
        }
    }
    fn mount_tmpfs(&mut self, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.mount_tmpfs(target),
            MounterBackend::Extract(m) => m.mount_tmpfs(target),
            MounterBackend::Fallback(m) => m.mount_tmpfs(target),
        }
    }
    fn fallbacks(&self) -> Vec<PathBuf> {
        match self {
            MounterBackend::Fallback(m) => m.fallbacks(),
            MounterBackend::System(_) | MounterBackend::Extract(_) => Vec::new(),
        }
    }
}

// --- in-memory mount backend ------------------------------------------------

/// [`Mounter`] for tests and dry runs: records the mount set in memory and
/// creates the mount-point directory so path plumbing resolves, without any
/// privilege. It does not fabricate image contents.
#[derive(Debug, Default)]
pub struct MemoryMounter {
    mounted: BTreeSet<PathBuf>,
    /// Report every directory as unable to hold an overlay upper, the way a
    /// live system's overlay root does.
    pub on_overlay: bool,
    /// An ordered log of operations, for test assertions.
    pub ops: Vec<String>,
}

impl MemoryMounter {
    pub fn mounts(&self) -> &BTreeSet<PathBuf> {
        &self.mounted
    }
}

impl Mounter for MemoryMounter {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        self.ops.push(format!("erofs {} -> {}", image.display(), target.display()));
        self.mounted.insert(target.to_path_buf());
        Ok(())
    }

    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        self.ops.push(format!(
            "overlay lower={} upper={} work={} -> {}",
            lower.display(),
            upper.display(),
            work.display(),
            target.display()
        ));
        self.mounted.insert(target.to_path_buf());
        Ok(())
    }

    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        self.ops.push(format!("bind {} -> {}", source.display(), target.display()));
        self.mounted.insert(target.to_path_buf());
        Ok(())
    }

    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        self.ops.push(format!("umount {}", target.display()));
        self.mounted.remove(target);
        Ok(())
    }

    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        Ok(self.mounted.contains(target))
    }

    fn upper_supported(&self, _dir: &Path) -> Result<bool, Error> {
        Ok(!self.on_overlay)
    }

    fn mount_tmpfs(&mut self, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        self.ops.push(format!("tmpfs -> {}", target.display()));
        self.mounted.insert(target.to_path_buf());
        Ok(())
    }
}

// --- filesystem helpers -----------------------------------------------------

fn mkdir_p(dir: &Path) -> Result<(), Error> {
    fsops::mkdir_p(dir).map_err(Error::Store)
}

fn valid_kver(kver: &str) -> Result<(), Error> {
    kernel::valid_kver(kver).map_err(Error::Store)
}

const KMODDIR_TARGET: &str = "../../../modules";

/// Point `link` at the kver's overlay mount point, replacing anything else
/// there. A symlink rather than a second mount: dracut-install derives each
/// module's place in the initrd from the path string, not its resolved target.
fn link_kmoddir(link: &Path) -> Result<(), Error> {
    if fs::read_link(link).is_ok_and(|t| t == Path::new(KMODDIR_TARGET)) {
        return Ok(());
    }
    if let Some(parent) = link.parent() {
        mkdir_p(parent)?;
    }
    fsops::remove_file_idem(link).map_err(Error::Store)?;
    vlog!("ln -s {KMODDIR_TARGET} {}", link.display());
    std::os::unix::fs::symlink(KMODDIR_TARGET, link)
        .map_err(|e| Error::Store(format!("symlink {}: {e}", link.display())))
}
