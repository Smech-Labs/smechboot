//! systemd-boot ESP adapter: the concrete [`EspWriter`] backend.
//!
//! It "rolls" the boot menu to mirror the keep-set -- writing one BLS Type 1
//! entry per kept kernel plus `loader.conf`, copying `vmlinuz`/`initrd` out of
//! boot-manager's cache onto `$BOOT`, and retiring entries on reap. `$BOOT` is
//! the FAT ESP or, on the XBOOTLDR split, the ext4 `/boot`; the layout is
//! identical either way.
//!
//! Layout (kernel-install conventions):
//!
//! ```text
//! $BOOT/loader/loader.conf                     default, timeout, logo-text; other lines kept
//! $BOOT/loader/entries/<token>-<kver>.conf     one BLS Type 1 entry per kernel
//! $BOOT/<token>/<kver>/linux                    vmlinuz copy
//! $BOOT/<token>/<kver>/initrd                   initrd copy (microcode prepended)
//! $BOOT/<token>/<kver>/initrd.key               the copy's InitrdArtifact key
//! ```
//!
//! A unique kver (distinct `CONFIG_LOCALVERSION` per type) pins one kernel's
//! bytes and every copy is published whole, so a `linux` already on `$BOOT` at
//! the source's size is the right one. That is what makes `ensure` cheap and
//! idempotent without hashing tens of MB each pass. An initrd is not pinned by
//! the kver -- a new generator template rebuilds it -- so its key is recorded
//! beside it and a changed key is recopied.
//!
//! The saved default (`LoaderEntryDefault`) and the one-shot entry
//! (`LoaderEntryOneShot`) are firmware state, not `$BOOT` files, so they sit
//! behind the [`EntryDefault`] seam: [`EfiVarEntryDefault`] for real hardware,
//! [`MemoryEntryDefault`] for tests.
//!
//! ### Boot counting
//!
//! With `tries > 0` a kernel with no success marker yet gets its entry written
//! as `<token>-<kver>+<tries>.conf`. systemd-boot decrements that counter by
//! renaming the file on each attempt (`+2-1`, `+1-2`, ...), and
//! systemd-bless-boot drops it entirely on the first boot that reaches
//! `boot-complete.target`. So the name this module wrote is NOT the name it
//! will find next pass, and every lookup goes through [`find_entry`] rather
//! than reconstructing a path.
//!
//! Two consequences worth stating. The entry *id* -- what `LoaderEntryDefault`
//! and `LoaderEntryOneShot` store -- is the counter-free name, per the Boot Loader Specification, so
//! the saved default survives the renames. And the renaming happens on FAT: a
//! lost bless rename leaves the counter in place, so systemd-boot keeps
//! counting down and eventually demotes a kernel that boots perfectly well.
//! The success marker lives on the root filesystem and is the durable answer,
//! so `ensure` re-does the rename itself for any kernel the journal says is
//! good. That is idempotent, and it heals an ESP that lost the rename.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::esp::{DefaultEntry, EspWriter};
use crate::fsops;
use crate::initrd::InitrdArtifact;
use crate::kernel::Kernel;
use crate::vlog;
use crate::Error;

/// systemd-boot loader GUID, for the `LoaderEntryDefault` EFI variable.
const LOADER_GUID: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// Read/write the saved default entry id and set the one-shot entry. The id is
/// the entry's `.conf` filename, e.g. `abcd-6.18.2-stable.conf`.
pub trait EntryDefault {
    /// The currently saved default entry id, or None if unset.
    fn get(&self) -> Result<Option<String>, Error>;
    /// Persist `entry_id` as the saved default.
    fn set(&mut self, entry_id: &str) -> Result<(), Error>;
    /// Boot `entry_id` on the next start only.
    fn set_oneshot(&mut self, entry_id: &str) -> Result<(), Error>;
}

#[derive(Debug, Clone)]
pub struct SystemdBootConfig {
    /// `$BOOT`: the FAT ESP mount, or the ext4 `/boot` on the XBOOTLDR split.
    pub boot_root: PathBuf,
    /// Entry token (kernel-install `$KERNEL_INSTALL_ENTRY_TOKEN`); usually the
    /// machine-id. Namespaces entries and on-`$BOOT` kernel directories.
    pub entry_token: String,
    /// Kernel command line, emitted as the entry `options` line.
    pub cmdline: String,
    /// `loader.conf` menu timeout, in seconds.
    pub timeout: u32,
    /// `loader.conf` `logo-text yes` or `no`.
    pub logo_text: bool,
    /// Boot-counting tries stamped into a fresh entry's filename. 0 disables
    /// counting -- the right setting for a loader that does not implement it,
    /// which today is every loader except systemd-boot.
    pub tries: u32,
    /// What the entry title calls the system, ahead of the kver; see
    /// [`release_name`]. `None` falls back to the kernel type.
    pub name: Option<String>,
}

/// The release name for entry titles: os-release `VERSION_CODENAME`, which the
/// spec keeps lower-case, with its first letter raised for display
/// ("bookworm" -> "Bookworm"). `None` when the field is absent or empty.
pub fn release_name(os_release: &str) -> Option<String> {
    let value = os_release
        .lines()
        .find_map(|l| l.trim().strip_prefix("VERSION_CODENAME="))?
        .trim()
        .trim_matches(|c| c == '"' || c == '\'');
    let mut chars = value.chars();
    let first = chars.next()?;
    if !value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return None;
    }
    Some(first.to_ascii_uppercase().to_string() + chars.as_str())
}

pub struct SystemdBootEsp<D: EntryDefault> {
    cfg: SystemdBootConfig,
    default: D,
    /// Whether this pass has already written `loader.conf` (see
    /// [`Self::ensure_loader_conf`]).
    loader_conf_written: bool,
    /// Bytes free on `$BOOT`; [`statvfs_free`] outside tests.
    free_space: FreeSpace,
}

/// Measures the bytes still free for writing on the filesystem holding a
/// path.
pub type FreeSpace = fn(&Path) -> std::io::Result<u64>;

/// Headroom over the raw byte count of a kernel's copies: FAT rounds every
/// file up to a cluster (up to 64 KiB), and the entry, key and directory take
/// a few more.
const ESP_SLACK: u64 = 1 << 20;

pub fn statvfs_free(path: &Path) -> std::io::Result<u64> {
    let st = rustix::fs::statvfs(path)?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

impl<D: EntryDefault> SystemdBootEsp<D> {
    pub fn new(cfg: SystemdBootConfig, default: D) -> Self {
        SystemdBootEsp { cfg, default, loader_conf_written: false, free_space: statvfs_free }
    }

    /// Replace how free space on `$BOOT` is measured -- for tests, which cannot
    /// fill a real filesystem on demand.
    pub fn with_free_space(mut self, f: FreeSpace) -> Self {
        self.free_space = f;
        self
    }

    /// Refuse, before writing a byte, a kernel whose copies would not fit:
    /// running out halfway leaves a `linux` with no `initrd` and no entry, and
    /// an `update` that fails on every pass after.
    fn check_room(&self, kver: &str, needed: u64) -> Result<(), Error> {
        if needed == 0 {
            return Ok(());
        }
        let root = &self.cfg.boot_root;
        let free = (self.free_space)(root)
            .map_err(|e| Error::Esp(format!("statvfs {}: {e}", root.display())))?;
        let needed = needed + ESP_SLACK;
        vlog!("esp: {kver} needs {} KiB, {} KiB free", needed >> 10, free >> 10);
        if needed > free {
            return Err(Error::EspFull(format!(
                "{kver} needs {} MiB on {}, {} MiB free",
                needed.div_ceil(1 << 20),
                root.display(),
                free >> 20
            )));
        }
        Ok(())
    }

    fn entries_dir(&self) -> PathBuf {
        self.cfg.boot_root.join("loader/entries")
    }

    /// `<token>-<kver>`: the entry id, which is the filename minus `.conf` and
    /// minus any boot counter.
    fn entry_stem(&self, kver: &str) -> String {
        format!("{}-{}", self.cfg.entry_token, kver)
    }

    /// The counter-free filename: what a blessed entry is called, and what the
    /// saved default stores.
    fn entry_id(&self, kver: &str) -> String {
        format!("{}.conf", self.entry_stem(kver))
    }

    fn settled_path(&self, kver: &str) -> PathBuf {
        self.entries_dir().join(self.entry_id(kver))
    }

    /// The name to create for a kernel that has no entry yet. A kernel already
    /// marked good is written settled: it has nothing left to prove, and
    /// counting it down again could only demote it.
    fn fresh_entry_name(&self, kernel: &Kernel) -> String {
        if self.cfg.tries > 0 && !kernel.booted_ok {
            format!("{}+{}.conf", self.entry_stem(&kernel.kver), self.cfg.tries)
        } else {
            self.entry_id(&kernel.kver)
        }
    }

    /// This kver's entry under whatever name it currently carries, since
    /// systemd-boot and systemd-bless-boot both rename it out from under us.
    fn find_entry(&self, kver: &str) -> Result<Option<PathBuf>, Error> {
        let settled = self.settled_path(kver);
        if settled.exists() {
            return Ok(Some(settled));
        }
        let stem = self.entry_stem(kver);
        for ent in fsops::read_dir_or_empty(&self.entries_dir()).map_err(Error::Esp)? {
            let name = ent.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(base) = name.strip_suffix(".conf") else { continue };
            if strip_counter(base) == stem {
                return Ok(Some(ent.path()));
            }
        }
        Ok(None)
    }

    /// Redo systemd-bless-boot's rename for a kernel the journal says booted.
    /// See the boot-counting note in the module docs: the marker is durable
    /// and the FAT rename is not, so this is the half that can be repeated.
    fn settle_if_booted(&self, kernel: &Kernel, entry: PathBuf) -> Result<PathBuf, Error> {
        let settled = self.settled_path(&kernel.kver);
        if !kernel.booted_ok || entry == settled {
            return Ok(entry);
        }
        vlog!("esp: bless {} -> {}", entry.display(), settled.display());
        fs::rename(&entry, &settled)
            .map_err(|e| Error::Esp(format!("rename {} -> {}: {e}", entry.display(), settled.display())))?;
        Ok(settled)
    }

    /// `$BOOT`-relative directory holding a kernel's copied image + initrd.
    fn kernel_dir(&self, kver: &str) -> PathBuf {
        self.cfg.boot_root.join(&self.cfg.entry_token).join(kver)
    }

    /// Map a saved entry id back to its kver, but only if it belongs to our
    /// token.
    fn kver_of(&self, entry_id: &str) -> Option<String> {
        let stem = entry_id.strip_suffix(".conf").unwrap_or(entry_id);
        // entry_stem("") is the `<token>-` prefix entry_stem builds, so the parse
        // side cannot drift from the format side.
        strip_counter(stem).strip_prefix(&self.entry_stem("")).map(str::to_string)
    }

    fn entry_contents(&self, kernel: &Kernel, has_initrd: bool) -> String {
        let token = &self.cfg.entry_token;
        let kver = &kernel.kver;
        // Emitted only for tiers that produce an initrd; the no-initrd tier drops
        // the line so firmware boots vmlinuz directly.
        let initrd_line = if has_initrd {
            format!("initrd     /{token}/{kver}/initrd\n")
        } else {
            String::new()
        };
        // `sort-key` groups by type; systemd-boot orders same-key entries by the
        // `version` field, newest first -- so menu order is policy-controlled.
        let name = self.cfg.name.as_deref().unwrap_or(&kernel.ktype);
        format!(
            "title      {name} {kver}\n\
             version    {kver}\n\
             sort-key   {ktype}\n\
             machine-id {token}\n\
             linux      /{token}/{kver}/linux\n\
             {initrd_line}\
             options    {cmdline}\n",
            ktype = kernel.ktype,
            // One line whatever the caller passed: a newline would end
            // `options` and start keys systemd-boot ignores.
            cmdline = self.cfg.cmdline.split_whitespace().collect::<Vec<_>>().join(" "),
        )
    }

    /// Our lines first, then every line of `existing` that is not one of them
    /// -- an administrator's `editor no` must survive the rewrite.
    fn loader_conf_contents(&self, existing: &str) -> String {
        let mut out = format!(
            "default @saved\ntimeout {}\nlogo-text {}\n",
            self.cfg.timeout,
            if self.cfg.logo_text { "yes" } else { "no" }
        );
        for line in existing.lines() {
            let key = line.split_whitespace().next();
            if !matches!(key, Some("default" | "timeout" | "logo-text")) {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }

    /// `loader.conf` depends only on config, so one write per pass covers every
    /// kernel -- `ensure` is called once per kept kernel and would otherwise
    /// re-read the file off FAT each time.
    fn ensure_loader_conf(&mut self) -> Result<(), Error> {
        if self.loader_conf_written {
            return Ok(());
        }
        let path = self.cfg.boot_root.join("loader/loader.conf");
        let existing = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(Error::Esp(format!("read {}: {e}", path.display()))),
        };
        let contents = self.loader_conf_contents(&existing);
        fsops::write_if_changed(&path, contents.as_bytes()).map_err(Error::Esp)?;
        self.loader_conf_written = true;
        Ok(())
    }
}

impl<D: EntryDefault> EspWriter for SystemdBootEsp<D> {
    fn ensure(
        &mut self,
        kernel: &Kernel,
        vmlinuz: &Path,
        initrd: Option<&InitrdArtifact>,
    ) -> Result<(), Error> {
        let kver = &kernel.kver;
        let dir = self.kernel_dir(kver);
        let dst_linux = dir.join("linux");
        let dst_initrd = dir.join("initrd");
        let dst_key = dir.join("initrd.key");
        // The key is written after the bytes, so a crash between the two
        // reads as a stale key and recopies.
        let recopy_initrd = initrd.is_some_and(|art| {
            art.fresh || fs::read_to_string(&dst_key).ok().as_deref() != Some(art.key.as_str())
        });
        let needed = copy_cost(vmlinuz, &dst_linux, false)?
            + initrd.map_or(Ok(0), |art| copy_cost(&art.path, &dst_initrd, recopy_initrd))?;
        self.check_room(kver, needed)?;

        fsops::mkdir_p(&dir).map_err(Error::Esp)?;
        fsops::copy_if_absent(vmlinuz, &dst_linux).map_err(Error::Esp)?;
        match initrd {
            Some(art) => {
                if recopy_initrd {
                    fsops::copy(&art.path, &dst_initrd).map_err(Error::Esp)?;
                } else {
                    fsops::copy_if_absent(&art.path, &dst_initrd).map_err(Error::Esp)?;
                }
                fsops::write_if_changed(&dst_key, art.key.as_bytes()).map_err(Error::Esp)?;
            }
            // No-initrd tier: clear a copy left by a prior tiered config so the
            // entry never points at a dead file.
            None => {
                if dst_initrd.exists() {
                    vlog!("esp: rm {} (no-initrd tier)", dst_initrd.display());
                }
                fsops::remove_file_idem(&dst_initrd).map_err(Error::Esp)?;
                fsops::remove_file_idem(&dst_key).map_err(Error::Esp)?;
            }
        }

        // Whatever name the entry carries now -- writing to a reconstructed
        // path would resurrect a settled entry under its old counted name and
        // start the countdown over on every pass.
        let entry = match self.find_entry(kver)? {
            Some(found) => self.settle_if_booted(kernel, found)?,
            None => self.entries_dir().join(self.fresh_entry_name(kernel)),
        };
        vlog!("esp: entry {}", entry.display());
        // write_if_changed creates loader/entries as the entry's parent.
        fsops::write_if_changed(&entry, self.entry_contents(kernel, initrd.is_some()).as_bytes())
            .map_err(Error::Esp)?;

        self.ensure_loader_conf()
    }

    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error> {
        let entry = self
            .find_entry(&kernel.kver)?
            .unwrap_or_else(|| self.settled_path(&kernel.kver));
        vlog!("esp: rm {}", entry.display());
        fsops::remove_file_idem(&entry).map_err(Error::Esp)?;
        let dir = self.kernel_dir(&kernel.kver);
        vlog!("esp: rm -r {}", dir.display());
        fsops::remove_dir_idem(&dir).map_err(Error::Esp)
    }

    fn default_entry(&self) -> Result<DefaultEntry, Error> {
        Ok(match self.default.get()? {
            None => DefaultEntry::Unset,
            Some(id) => match self.kver_of(&id) {
                Some(kver) => DefaultEntry::Ours(kver),
                None => DefaultEntry::Foreign(id),
            },
        })
    }

    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error> {
        let id = self.entry_id(&kernel.kver);
        vlog!("esp: saved default -> {id}");
        self.default.set(&id)
    }

    fn arm_trial(&mut self, kernel: &Kernel) -> Result<bool, Error> {
        let Some(entry) = self.find_entry(&kernel.kver)? else {
            vlog!("esp: no entry for {}; nothing to try", kernel.kver);
            return Ok(false);
        };
        let spent = entry
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(tries_left)
            .is_some_and(|left| left == 0);
        if spent {
            vlog!("esp: {} has no boot-counting tries left; not trying it again", entry.display());
            return Ok(false);
        }
        let id = self.entry_id(&kernel.kver);
        vlog!("esp: one-shot -> {id}");
        self.default.set_oneshot(&id)?;
        Ok(true)
    }
}

// --- saved-default backends -------------------------------------------------

/// In-memory [`EntryDefault`] for tests and dry runs.
#[derive(Debug, Default, Clone)]
pub struct MemoryEntryDefault {
    pub current: Option<String>,
    pub oneshot: Option<String>,
}

impl EntryDefault for MemoryEntryDefault {
    fn get(&self) -> Result<Option<String>, Error> {
        Ok(self.current.clone())
    }
    fn set(&mut self, entry_id: &str) -> Result<(), Error> {
        self.current = Some(entry_id.to_string());
        Ok(())
    }
    fn set_oneshot(&mut self, entry_id: &str) -> Result<(), Error> {
        self.oneshot = Some(entry_id.to_string());
        Ok(())
    }
}

/// Real `LoaderEntryDefault` access. Reads efivarfs directly; writes via
/// `bootctl set-default` and `set-oneshot`, which handle the efivarfs immutable
/// flag and need a systemd-boot UEFI environment.
#[derive(Debug, Clone)]
pub struct EfiVarEntryDefault {
    efivars: PathBuf,
}

impl Default for EfiVarEntryDefault {
    fn default() -> Self {
        EfiVarEntryDefault { efivars: PathBuf::from("/sys/firmware/efi/efivars") }
    }
}

const EFIVARFS_MAGIC: u32 = 0xde5e_81e4;

impl EfiVarEntryDefault {
    /// Read variables from `path` instead of `/sys/firmware/efi/efivars`.
    pub fn with_efivars(mut self, path: impl Into<PathBuf>) -> Self {
        self.efivars = path.into();
        self
    }

    /// Why a loader variable cannot be written, or None when it can. These are
    /// the two cases `bootctl set-default` refuses as "Not booted with a
    /// supported boot loader": efivarfs is not mounted, or the boot did not go
    /// through systemd-boot, which is what publishes `LoaderInfo`.
    fn unavailable(&self) -> Option<String> {
        match rustix::fs::statfs(&self.efivars) {
            Ok(st) if st.f_type as u32 == EFIVARFS_MAGIC => {}
            Ok(_) => return Some(format!("{} is not an efivarfs mount", self.efivars.display())),
            Err(e) => return Some(format!("statfs {}: {e}", self.efivars.display())),
        }
        let info = self.efivars.join(format!("LoaderInfo-{LOADER_GUID}"));
        (!info.exists()).then(|| format!("no {}: this boot did not go through systemd-boot", info.display()))
    }
}

impl EntryDefault for EfiVarEntryDefault {
    fn get(&self) -> Result<Option<String>, Error> {
        let path = self.efivars.join(format!("LoaderEntryDefault-{LOADER_GUID}"));
        let raw = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::Esp(format!("read {}: {e}", path.display()))),
        };
        Ok(decode_efivar_string(&raw))
    }

    fn set(&mut self, entry_id: &str) -> Result<(), Error> {
        self.bootctl("set-default", entry_id)
    }

    fn set_oneshot(&mut self, entry_id: &str) -> Result<(), Error> {
        self.bootctl("set-oneshot", entry_id)
    }
}

impl EfiVarEntryDefault {
    fn bootctl(&self, verb: &str, entry_id: &str) -> Result<(), Error> {
        if let Some(why) = self.unavailable() {
            return Err(Error::EfiVarsUnavailable(why));
        }
        vlog!("exec bootctl {verb} {entry_id}");
        let status = Command::new("bootctl")
            .arg(verb)
            .arg(entry_id)
            .status()
            .map_err(|e| Error::Esp(format!("spawn bootctl: {e}")))?;
        if !status.success() {
            return Err(Error::Esp(format!("bootctl {verb} {entry_id} failed: {status}")));
        }
        Ok(())
    }
}

/// Decode an efivarfs string variable: a 4-byte attribute word, then a
/// NUL-terminated UTF-16LE string. None when the string is empty.
pub fn decode_efivar_string(raw: &[u8]) -> Option<String> {
    let units: Vec<u16> = raw
        .get(4..)
        .unwrap_or(&[])
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .take_while(|&u| u != 0)
        .collect();
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

// --- filesystem helpers -----------------------------------------------------

/// A `.conf` stem minus a trailing `+<left>[-<done>]` boot counter.
///
/// Both numbers are systemd-boot's, written by renaming the file; the entry id
/// is what is left. A `+` not followed by a counter stays put -- a kver may
/// legitimately end in one.
/// Bytes a copy of `src` to `dst` would add while it is staged: none when
/// `dst` already holds it (the rule [`fsops::copy_if_absent`] applies), else
/// the whole of `src` -- an atomic replace holds the old file until the
/// rename, so it never pays for itself.
fn copy_cost(src: &Path, dst: &Path, always: bool) -> Result<u64, Error> {
    let len = fs::metadata(src).map_err(|e| Error::Esp(format!("stat {}: {e}", src.display())))?.len();
    let present = !always && fs::metadata(dst).is_ok_and(|m| m.len() == len);
    Ok(if present { 0 } else { len })
}

fn strip_counter(stem: &str) -> &str {
    match stem.rsplit_once('+') {
        Some((base, counter)) if is_counter(counter) => base,
        _ => stem,
    }
}

fn is_counter(s: &str) -> bool {
    let (left, done) = match s.split_once('-') {
        Some((l, d)) => (l, Some(d)),
        None => (s, None),
    };
    let digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    digits(left) && done.is_none_or(digits)
}

/// The tries a counted `.conf` stem has left, or None when it carries no
/// counter.
fn tries_left(stem: &str) -> Option<u32> {
    let (_, counter) = stem.rsplit_once('+')?;
    if !is_counter(counter) {
        return None;
    }
    counter.split('-').next()?.parse().ok()
}
