//! Host-generated initrd (tier 3): shell out to a generator command named
//! entirely by config, so boot-manager carries no knowledge of any specific
//! tool. The config supplies a command template -- an argv whose elements may
//! contain the placeholders `{kver}`, `{modules_dir}`, `{output}` and
//! `{sysroot}` -- which `resolve` substitutes and hands to a [`Generator`] to
//! run. dracut,
//! mkinitcpio, or a bespoke script all drop in with zero code here; picking the
//! flags is the template's job. Early microcode is not: [`crate::microcode`]
//! prepends it to whatever this tier resolves.
//!
//! Generated initrds are cached under `<state>/initrds/<kver>/<key>.img`, keyed
//! by an inputs hash of `(kver, template)`, plus the kernel's
//! [`local_modules`](Kernel::local_modules) fingerprint when it has one. A
//! unique `<kver>` pins the shipped modules (the crate-wide invariant), so only
//! what this machine built on top -- DKMS -- needs hashing; leaving it out when
//! there is none keeps the key a machine without DKMS always had. The template
//! stands in for "engine + config". It is hashed
//! before substitution, so a compose-time pass rooted elsewhere and the booted
//! system's own pass share a key -- which is what lets the booted system reuse
//! the initrd its installer built. `resolve`
//! regenerates only on a cache miss and reaps superseded keys so `/var` does not
//! accumulate stale images.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::initrd::{InitrdArtifact, InitrdProvider};
use crate::kernel::{self, Kernel};
use crate::vlog;
use crate::Error;

/// Runs a fully-substituted generator argv. The command must create the initrd
/// at `output`; `HostInitrd` verifies that afterwards.
pub trait Generator {
    fn generate(&mut self, argv: &[String], output: &Path) -> Result<(), Error>;
}

pub struct HostInitrd<G: Generator> {
    /// Initrd cache root: `<state>/initrds`.
    dir: PathBuf,
    /// Command template; elements may contain `{kver}`/`{modules_dir}`/
    /// `{output}`/`{sysroot}`.
    template: Vec<String>,
    /// The root filesystem the initrd is for: `/` on a live system, the tree
    /// being composed at compose time. The generator's own tooling and config
    /// (dracut's modules, udev rules, `/etc/dracut.conf.d`) come from there,
    /// not from whatever machine happens to run the pass.
    sysroot: PathBuf,
    generator: G,
}

impl<G: Generator> HostInitrd<G> {
    /// Cache rooted under `state_dir` (usually the same `/var/lib/boot-manager`
    /// the kernel cache uses), driving `generator` with `template`.
    pub fn new(state_dir: impl Into<PathBuf>, template: Vec<String>, generator: G) -> Self {
        HostInitrd { dir: state_dir.into().join("initrds"), template, sysroot: PathBuf::from("/"), generator }
    }

    /// Substitute `{sysroot}` with `sysroot` instead of `/`.
    pub fn with_sysroot(mut self, sysroot: impl Into<PathBuf>) -> Self {
        self.sysroot = sysroot.into();
        self
    }

    /// Borrow the generator -- lets tests inspect recorded invocations.
    pub fn generator(&self) -> &G {
        &self.generator
    }

    fn substitute(&self, kver: &str, modules_dir: &Path, output: &Path) -> Vec<String> {
        let modules = modules_dir.to_string_lossy();
        let out = output.to_string_lossy();
        let sysroot = self.sysroot.to_string_lossy();
        self.template
            .iter()
            .map(|a| {
                a.replace("{kver}", kver)
                    .replace("{modules_dir}", &modules)
                    .replace("{output}", &out)
                    .replace("{sysroot}", &sysroot)
            })
            .collect()
    }
}

impl<G: Generator> InitrdProvider for HostInitrd<G> {
    fn retain(&mut self, keep: &BTreeSet<String>) -> Result<(), Error> {
        crate::initrd::retain_kvers(&self.dir, keep)
    }

    fn resolve(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        self.build(kernel, modules_dir, false)
    }

    fn regenerate(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        self.build(kernel, modules_dir, true)
    }
}

impl<G: Generator> HostInitrd<G> {
    fn build(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
        force: bool,
    ) -> Result<Option<InitrdArtifact>, Error> {
        let kver = &kernel.kver;
        valid_kver(kver)?;
        let key = inputs_key(kver, &self.template, kernel.local_modules.as_deref());
        let kdir = self.dir.join(kver);
        let out = kdir.join(format!("{key}.img"));

        // Cache hit: an initrd for this exact (kver, template) already exists.
        if out.exists() && !force {
            vlog!("initrd: cache hit {}", out.display());
            return Ok(Some(InitrdArtifact { path: out, key, fresh: false }));
        }

        crate::fsops::mkdir_p(&kdir).map_err(Error::Initrd)?;
        // Reap initrds from superseded inputs (e.g. a changed template) and
        // temps a killed generator left, so a kver's cache dir never
        // accumulates. Not worth failing a pass over.
        for entry in crate::fsops::read_dir_or_empty(&kdir).map_err(Error::Initrd)? {
            let path = entry.path();
            if path == out || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            vlog!("initrd: rm superseded {}", path.display());
            if let Err(e) = crate::fsops::remove_file_idem(&path) {
                eprintln!("warning: cannot remove a superseded initrd: {e}");
            }
        }

        // The generator writes a sibling temp that keeps the `.img` extension,
        // published only once it succeeds: a cache hit is trusted as complete.
        let tmp = crate::atomic::staging_path(&out, true)
            .map_err(|e| Error::Initrd(format!("stage {}: {e}", out.display())))?;
        let argv = self.substitute(kver, modules_dir, &tmp);
        vlog!("initrd: generating {} with: {}", out.display(), argv.join(" "));
        let generated = self.generator.generate(&argv, &tmp).and_then(|()| {
            if !tmp.exists() {
                return Err(Error::Initrd(format!(
                    "generator produced no initrd at {}; does the command template include {{output}}?",
                    tmp.display()
                )));
            }
            crate::atomic::publish(&tmp, &out)
                .map_err(|e| Error::Initrd(format!("publish {}: {e}", out.display())))
        });
        if generated.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        generated?;
        Ok(Some(InitrdArtifact { path: out, key, fresh: true }))
    }
}

/// FNV-1a over `(kver, template, local)`. Non-cryptographic and
/// dependency-free -- a cache key, not a trust boundary -- and stable across
/// builds so the `/var` cache survives upgrades (a format change merely forces
/// one rebuild).
fn inputs_key(kver: &str, template: &[String], local: Option<&str>) -> String {
    let mut buf = String::from(kver);
    for arg in template {
        buf.push('\0');
        buf.push_str(arg);
    }
    if let Some(fp) = local {
        // Cannot collide with a template element: those never hold a NUL.
        buf.push_str("\0\0local=");
        buf.push_str(fp);
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in buf.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Guards the initrd cache dir against the external kver on
/// [`HostInitrd::resolve`], mirroring the other backends.
fn valid_kver(kver: &str) -> Result<(), Error> {
    kernel::valid_kver(kver).map_err(Error::Initrd)
}

/// Real generator: spawns the argv as a subprocess and requires success.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommandGenerator;

impl Generator for CommandGenerator {
    fn generate(&mut self, argv: &[String], _output: &Path) -> Result<(), Error> {
        let (prog, rest) =
            argv.split_first().ok_or_else(|| Error::Initrd("empty generator command template".into()))?;
        let status = Command::new(prog)
            .args(rest)
            .status()
            .map_err(|e| Error::Initrd(format!("spawn {}: {e}", argv.join(" "))))?;
        if !status.success() {
            return Err(Error::Initrd(format!("generator `{}` failed: {status}", argv.join(" "))));
        }
        Ok(())
    }
}

/// Recording [`Generator`] for tests: logs each argv and writes a stub initrd to
/// `output`, so a second `resolve` takes the cache-hit path.
#[derive(Debug, Default)]
pub struct MemoryGenerator {
    pub calls: Vec<Vec<String>>,
}

impl Generator for MemoryGenerator {
    fn generate(&mut self, argv: &[String], output: &Path) -> Result<(), Error> {
        self.calls.push(argv.to_vec());
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::Initrd(format!("mkdir {}: {e}", parent.display())))?;
        }
        fs::write(output, b"INITRD").map_err(|e| Error::Initrd(format!("write {}: {e}", output.display())))
    }
}
