//! `/var` boot journal: the concrete [`BootJournal`] backend.
//!
//! Success markers are files under a writable state dir (`/var/lib/boot-manager`
//! by default): one empty-ish file per kver that has *successfully* booted. The
//! marker's existence is the signal; its content is only for debugging. Markers
//! live on writable state, never in the sealed slice or on the ESP.
//!
//! The same dir holds `default-seeded`: the kver boot-manager last wrote as the
//! loader's saved default. It lives here, not on the ESP, because it must not be
//! lost when the FAT one is -- it is what lets a pass tell its own seed from a
//! user's menu pick (see [`crate::policy::choose_default`]).
//!
//! The running kver is read from `/proc/sys/kernel/osrelease` (identical to
//! `uname -r`). At image-build / compose time there is no running kernel -- the
//! operator constructs the journal with [`RunningSource::Absent`], which makes
//! `update` ensure the keep-set but refuse to reap (see `docs/DESIGN.md` 6.1).

use std::fs;
use std::path::PathBuf;

use crate::journal::BootJournal;
use crate::kernel;
use crate::runtime::OSRELEASE;
use crate::vlog;
use crate::Error;

/// Where the running kver comes from.
#[derive(Debug, Clone)]
pub enum RunningSource {
    /// Read `uname -r` from this file (default `/proc/sys/kernel/osrelease`).
    Proc(PathBuf),
    /// A known kver, supplied explicitly.
    Fixed(String),
    /// No running kernel -- build-time/compose pass; forces `gc_skipped`.
    Absent,
}

pub struct VarJournal {
    state_dir: PathBuf,
    running: RunningSource,
}

impl VarJournal {
    /// Journal rooted at `state_dir` (e.g. `/var/lib/boot-manager`), reading the
    /// running kver from `/proc/sys/kernel/osrelease`.
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        VarJournal {
            state_dir: state_dir.into(),
            running: RunningSource::Proc(PathBuf::from(OSRELEASE)),
        }
    }

    /// Override where the running kver is determined (tests, fixed live kver, or
    /// build-time `Absent`).
    pub fn with_running(mut self, running: RunningSource) -> Self {
        self.running = running;
        self
    }

    fn booted_dir(&self) -> PathBuf {
        self.state_dir.join("booted")
    }

    fn marker(&self, kver: &str) -> PathBuf {
        self.booted_dir().join(kver)
    }

    fn seeded_file(&self) -> PathBuf {
        self.state_dir.join("default-seeded")
    }
}

/// Guards the markers dir against an externally-supplied kver.
fn valid_kver(kver: &str) -> Result<(), Error> {
    kernel::valid_kver(kver).map_err(Error::Journal)
}

impl BootJournal for VarJournal {
    fn running_kver(&self) -> Result<Option<String>, Error> {
        match &self.running {
            RunningSource::Absent => Ok(None),
            RunningSource::Fixed(k) => Ok(Some(k.clone())),
            RunningSource::Proc(path) => match fs::read_to_string(path) {
                Ok(s) => {
                    let t = s.trim();
                    Ok((!t.is_empty()).then(|| t.to_string()))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(Error::Journal(format!("read {}: {e}", path.display()))),
            },
        }
    }

    fn is_booted_ok(&self, kver: &str) -> Result<bool, Error> {
        valid_kver(kver)?;
        Ok(self.marker(kver).exists())
    }

    fn report_booted(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        let dir = self.booted_dir();
        fs::create_dir_all(&dir).map_err(|e| Error::Journal(format!("mkdir {}: {e}", dir.display())))?;
        let marker = self.marker(kver);
        vlog!("journal: marker {}", marker.display());
        // Existence is the signal; writing the kver makes the file self-describing.
        // Idempotent: re-marking an already-good kver is a harmless overwrite.
        crate::atomic::write(&marker, format!("{kver}\n").as_bytes())
            .map_err(|e| Error::Journal(format!("write {}: {e}", marker.display())))
    }

    fn seeded_default(&self) -> Result<Option<String>, Error> {
        let path = self.seeded_file();
        match fs::read_to_string(&path) {
            Ok(s) => {
                let t = s.trim();
                Ok((!t.is_empty()).then(|| t.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Journal(format!("read {}: {e}", path.display()))),
        }
    }

    fn record_seeded_default(&mut self, kver: &str) -> Result<(), Error> {
        valid_kver(kver)?;
        fs::create_dir_all(&self.state_dir)
            .map_err(|e| Error::Journal(format!("mkdir {}: {e}", self.state_dir.display())))?;
        let path = self.seeded_file();
        vlog!("journal: seeded default {kver} -> {}", path.display());
        crate::atomic::write(&path, format!("{kver}\n").as_bytes())
            .map_err(|e| Error::Journal(format!("write {}: {e}", path.display())))
    }
}
