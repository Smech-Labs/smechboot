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
//! <state>/kernels/<kver>/modules/      overlay mount -> bind onto /lib/modules/<kver>
//! ```
//!
//! `materialize` mounts the image read-only, then stacks a writable overlay over
//! its `lib/modules/<kver>` so the base modules stay signed and immutable while
//! locally-built ones live in the upper. Mounting is privileged and external, so
//! it sits behind the [`Mounter`] seam: [`SystemMounter`] on real hardware,
//! [`MemoryMounter`] for tests and dry runs. Everything else -- copy-out,
//! metadata, layout, reaping -- is plain filesystem work.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::kernel::Kernel;
use crate::meta;
use crate::store::{KernelArtifacts, KernelCache};
use crate::vlog;
use crate::Error;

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
    fn modules_mnt(&self, kver: &str) -> PathBuf {
        self.kdir(kver).join("modules")
    }
    /// The base module tree inside the mounted image -- the overlay's lower dir.
    fn lower_modules(&self, kver: &str) -> PathBuf {
        self.image_mnt(kver).join("lib/modules").join(kver)
    }
}

impl<M: Mounter> KernelCache for VarKernelCache<M> {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Store(format!("read dir {}: {e}", self.dir.display()))),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| Error::Store(format!("read {}: {e}", self.dir.display())))?;
            let name = entry.file_name();
            let Some(kver) = name.to_str() else { continue };
            // A cache entry counts only once its bytes and metadata are both
            // present -- guards against a half-imported or half-reaped dir.
            if !self.image_erofs(kver).exists() || !self.meta_file(kver).exists() {
                continue;
            }
            let path = self.meta_file(kver);
            let text = fs::read_to_string(&path).map_err(|e| Error::Store(format!("read {}: {e}", path.display())))?;
            let (ktype, release) =
                meta::parse(&text).map_err(|m| Error::Store(format!("{}: {m}", path.display())))?;
            out.push(Kernel::new(kver, ktype, release));
        }
        out.sort_by(|a, b| a.kver.cmp(&b.kver));
        Ok(out)
    }

    fn import(&mut self, kernel: &Kernel, from: &KernelArtifacts) -> Result<(), Error> {
        let kver = &kernel.kver;
        valid_kver(kver)?;
        mkdir_p(&self.kdir(kver))?;

        // A unique kver pins the bytes, so an existing copy is the right copy --
        // copying is skipped when the destination is already present, which is
        // what makes import cheap and idempotent. (A same-fs backend may later
        // reflink here; a plain byte-copy is the always-correct baseline.)
        let dst = self.image_erofs(kver);
        if !dst.exists() {
            vlog!("copy {} -> {}", from.image.display(), dst.display());
            copy(&from.image, &dst)?;
        } else {
            vlog!("copy skipped, {} is already there", dst.display());
        }
        if let Some(devel) = &from.devel {
            let dst = self.devel_erofs(kver);
            if !dst.exists() {
                vlog!("copy {} -> {}", devel.display(), dst.display());
                copy(devel, &dst)?;
            }
        }
        // Persist metadata so list()/reap work without /usr, which an upgrade
        // may already have reaped.
        write_if_changed(&self.meta_file(kver), meta::render(&kernel.ktype, kernel.release).as_bytes())
    }

    fn materialize(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        let image = self.image_erofs(kver);
        if !image.exists() {
            return Err(Error::Store(format!("{kver} is not imported; cannot materialize")));
        }
        // Mountpoints and the overlay's writable dirs must exist before mounting.
        let image_mnt = self.image_mnt(kver);
        let upper = self.upper(kver);
        let work = self.work(kver);
        let modules_mnt = self.modules_mnt(kver);
        for d in [&image_mnt, &upper, &work, &modules_mnt] {
            mkdir_p(d)?;
        }

        if !self.mounter.is_mounted(&image_mnt)? {
            vlog!("materialize {kver}: image -> {}", image_mnt.display());
            self.mounter.mount_erofs(&image, &image_mnt)?;
        } else {
            vlog!("materialize {kver}: image already at {}", image_mnt.display());
        }
        if !self.mounter.is_mounted(&modules_mnt)? {
            vlog!("materialize {kver}: overlay -> {}", modules_mnt.display());
            self.mounter.mount_overlay(&self.lower_modules(kver), &upper, &work, &modules_mnt)?;
        } else {
            vlog!("materialize {kver}: overlay already at {}", modules_mnt.display());
        }
        Ok(())
    }

    fn evict(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        // Tear down top-down: the overlay's lower lives inside the image mount,
        // so the overlay must go before the image.
        let modules_mnt = self.modules_mnt(kver);
        if self.mounter.is_mounted(&modules_mnt)? {
            vlog!("umount {}", modules_mnt.display());
            self.mounter.unmount(&modules_mnt)?;
        }
        let image_mnt = self.image_mnt(kver);
        if self.mounter.is_mounted(&image_mnt)? {
            vlog!("umount {}", image_mnt.display());
            self.mounter.unmount(&image_mnt)?;
        }
        vlog!("rm -r {}", self.kdir(kver).display());
        remove_dir_idem(&self.kdir(kver))
    }

    fn vmlinuz(&self, kver: &str) -> Result<PathBuf, Error> {
        valid_kver(kver)?;
        Ok(self.image_mnt(kver).join("vmlinuz"))
    }

    fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error> {
        valid_kver(kver)?;
        Ok(self.modules_mnt(kver))
    }
}

// --- real mount backend -----------------------------------------------------

/// [`Mounter`] via `mount(8)`/`umount(8)`, reading `/proc/self/mountinfo` to
/// tell what is mounted. Requires privilege and a live kernel; not unit-tested.
#[derive(Debug, Clone)]
pub struct SystemMounter {
    mountinfo: PathBuf,
}

impl Default for SystemMounter {
    fn default() -> Self {
        SystemMounter { mountinfo: PathBuf::from("/proc/self/mountinfo") }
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
        // Compare against the canonical target; a not-yet-created mountpoint is
        // trivially not mounted.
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
        // mountinfo field 5 (0-based index 4) is the mount point. Our paths hold
        // no spaces, so the \040-style escaping never applies.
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
/// **This materializes less than a mount does, deliberately.** It extracts
/// `vmlinuz` and nothing else, because that is all the ESP write consumes; a
/// full extraction would unpack the entire depmod'd module tree into the image
/// being built, duplicating -- uncompressed -- the `image.erofs` sitting beside
/// it. The module overlay is not assembled at all: there is no running kernel
/// to serve modules to, and `mount-modules` establishes the real mount on the
/// first boot.
///
/// The consequence is that a compose-time `update` promises a *bootable menu*,
/// not a fully resident cache. That is the correct division: the entry points
/// at a kernel whose bytes are on the ESP, and the cache completes itself when
/// the system first runs. Do not use this backend on a live system.
#[derive(Debug, Clone)]
pub struct ExtractMounter {
    extractor: PathBuf,
}

impl Default for ExtractMounter {
    fn default() -> Self {
        ExtractMounter { extractor: PathBuf::from("fsck.erofs") }
    }
}

impl ExtractMounter {
    /// Override the extractor binary (erofs-utils' `fsck.erofs`).
    pub fn with_extractor(mut self, path: impl Into<PathBuf>) -> Self {
        self.extractor = path.into();
        self
    }
}

impl Mounter for ExtractMounter {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)?;
        // With --path naming a single file, --extract is the output FILE rather
        // than a directory to unpack into.
        run(Command::new(&self.extractor)
            .arg(format!("--extract={}", target.join("vmlinuz").display()))
            .arg("--path=/vmlinuz")
            .arg("--overwrite")
            .arg("--no-preserve-owner")
            .arg(image))?;
        if !target.join("vmlinuz").exists() {
            return Err(Error::Store(format!(
                "{} extracted no vmlinuz from {}",
                self.extractor.display(),
                image.display()
            )));
        }
        Ok(())
    }

    /// No lower tree was extracted, so there is nothing to stack. The mount
    /// point is created so `modules_dir()` resolves to a real path for anything
    /// that only inspects it; an initrd tier that reads modules out of it will
    /// find it empty, which is why the compose pass runs the `none` tier.
    fn mount_overlay(&mut self, _lower: &Path, _upper: &Path, _work: &Path, target: &Path) -> Result<(), Error> {
        mkdir_p(target)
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
    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        Ok(target.join("vmlinuz").exists())
    }
}

// --- backend selection ------------------------------------------------------

/// The [`Mounter`] an `update` pass runs with, chosen once at startup so the
/// manager stays a single concrete type.
#[derive(Debug)]
pub enum MounterBackend {
    System(SystemMounter),
    Extract(ExtractMounter),
}

impl Mounter for MounterBackend {
    fn mount_erofs(&mut self, image: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.mount_erofs(image, target),
            MounterBackend::Extract(m) => m.mount_erofs(image, target),
        }
    }
    fn mount_overlay(&mut self, lower: &Path, upper: &Path, work: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.mount_overlay(lower, upper, work, target),
            MounterBackend::Extract(m) => m.mount_overlay(lower, upper, work, target),
        }
    }
    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.bind(source, target),
            MounterBackend::Extract(m) => m.bind(source, target),
        }
    }
    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        match self {
            MounterBackend::System(m) => m.unmount(target),
            MounterBackend::Extract(m) => m.unmount(target),
        }
    }
    fn is_mounted(&self, target: &Path) -> Result<bool, Error> {
        match self {
            MounterBackend::System(m) => m.is_mounted(target),
            MounterBackend::Extract(m) => m.is_mounted(target),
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
}

// --- filesystem helpers -----------------------------------------------------

fn mkdir_p(dir: &Path) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(|e| Error::Store(format!("mkdir {}: {e}", dir.display())))
}

fn copy(src: &Path, dst: &Path) -> Result<(), Error> {
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| Error::Store(format!("copy {} -> {}: {e}", src.display(), dst.display())))
}

fn write_if_changed(path: &Path, contents: &[u8]) -> Result<(), Error> {
    if let Ok(existing) = fs::read(path) {
        if existing == contents {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        mkdir_p(parent)?;
    }
    crate::atomic::write(path, contents).map_err(|e| Error::Store(format!("write {}: {e}", path.display())))
}

fn remove_dir_idem(path: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Store(format!("rm -r {}: {e}", path.display()))),
    }
}

/// Reject a kver that would escape the cache dir; real kvers never contain these.
fn valid_kver(kver: &str) -> Result<(), Error> {
    if kver.is_empty() || kver == "." || kver == ".." || kver.contains('/') || kver.contains('\0') {
        return Err(Error::Store(format!("invalid kver: {kver:?}")));
    }
    Ok(())
}
