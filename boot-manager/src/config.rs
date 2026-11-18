//! `update` configuration, parsed from `/etc/boot-manager.toml`.
//!
//! The package trigger runs `boot-manager update` with no arguments, so every
//! knob comes from this file. It is a small TOML subset parsed by hand (no
//! `toml` dependency, matching [`crate::meta`]): top-level `key = value` lines,
//! one `[initrd]` section, `#` comments (full-line or after a value; a `#`
//! inside quotes is literal), and blank lines. Values are
//! quoted strings, bare integers, `true`/`false`, or a single-line array of
//! quoted strings.
//! Unknown keys and sections are errors -- a typo in boot config should fail
//! loudly, not silently drop a setting.
//!
//! ```toml
//! boot_root   = "/boot"
//! cmdline     = "root=LABEL=root ro"   # optional; else /etc/kernel/cmdline
//! entry_token = "abcd..."              # optional; else /etc/machine-id
//! timeout     = 2                      # seconds; the default
//! logo_text   = true                   # loader.conf logo-text yes|no
//! extra       = 1                      # extra booted kernels kept; the default
//! tries       = 3                      # boot-counting attempts; 0 disables
//!
//! [initrd]
//! tier     = "host"                    # none | host | thin
//! template = ["dracut", "--sysroot", "{sysroot}", "--kver", "{kver}", "--kmoddir", "{modules_dir}", "{output}"]
//! microcode = "early"                  # early | none; early is the default
//! ```

use std::path::PathBuf;

/// Which initrd tier `update` drives (see [`crate::initrd::InitrdBackend`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitrdTier {
    None,
    Host,
    Thin,
}

impl InitrdTier {
    /// Whether this tier reads the kernel's module tree to build its initrd.
    ///
    /// Such a tier needs a real module tree. Live, that rules out the
    /// extraction fallback, which reads `vmlinuz` alone; at compose time it
    /// makes the extract backend read the module tree out as well (see
    /// [`crate::var_cache::MounterBackend`]).
    pub fn reads_modules(self) -> bool {
        match self {
            InitrdTier::None => false,
            InitrdTier::Host | InitrdTier::Thin => true,
        }
    }
}

impl std::fmt::Display for InitrdTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InitrdTier::None => "none",
            InitrdTier::Host => "host",
            InitrdTier::Thin => "thin",
        })
    }
}

#[derive(Debug, Clone)]
pub struct InitrdConfig {
    pub tier: InitrdTier,
    /// Host-tier command template; `{kver}`/`{modules_dir}`/`{output}`/
    /// `{sysroot}` are substituted per kernel. Ignored by the other tiers.
    pub template: Vec<String>,
    /// Prepend an early microcode cpio from `{sysroot}/usr/lib/firmware` to
    /// every entry's initrd (see [`crate::microcode`]), on any tier.
    pub microcode: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// `$BOOT`: the FAT ESP mount, or ext4 `/boot` on the XBOOTLDR split.
    pub boot_root: PathBuf,
    /// Entry token; `None` means resolve from `/etc/machine-id` at runtime.
    pub entry_token: Option<String>,
    /// Kernel command line; `None` means resolve from `/etc/kernel/cmdline`.
    pub cmdline: Option<String>,
    /// `loader.conf` menu timeout, seconds.
    pub timeout: u32,
    /// `loader.conf` `logo-text`: systemd-boot keeps the menu hidden, names the
    /// booting entry under the firmware logo and waits `timeout` for Esc.
    pub logo_text: bool,
    /// Retention X: extra previously-booted kernels to keep per type.
    pub extra: usize,
    /// Boot-counting attempts stamped into a new entry, or 0 to disable.
    /// Only systemd-boot implements counting; a GRUB image sets 0 and relies
    /// on boot-manager-report-booted.service pulling boot-complete.target
    /// itself, which is loader-independent.
    pub tries: u32,
    pub initrd: InitrdConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            boot_root: PathBuf::from("/boot"),
            entry_token: None,
            cmdline: None,
            timeout: 2,
            logo_text: true,
            extra: 1,
            tries: 3,
            initrd: InitrdConfig { tier: InitrdTier::None, template: Vec::new(), microcode: true },
        }
    }
}

impl Config {
    /// Parse the config text. Absent keys keep their [`Default`] value.
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut cfg = Config::default();
        let mut in_initrd = false; // false = top-level section

        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            let n = i + 1;
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                match inner.trim() {
                    "initrd" => in_initrd = true,
                    other => return Err(format!("line {n}: unknown section [{other}]")),
                }
                continue;
            }
            let (key, val) = line
                .split_once('=')
                .ok_or_else(|| format!("line {n}: expected `key = value`, got {line:?}"))?;
            let val = crate::meta::strip_comment(val.trim()).map_err(|m| format!("line {n}: {m}"))?;
            let key = key.trim();
            match (in_initrd, key) {
                (false, "boot_root") => cfg.boot_root = PathBuf::from(unquote(val, n)?),
                (false, "entry_token") => cfg.entry_token = Some(unquote(val, n)?),
                (false, "cmdline") => cfg.cmdline = Some(unquote(val, n)?),
                (false, "timeout") => cfg.timeout = parse_int(val, n)?,
                (false, "logo_text") => cfg.logo_text = parse_bool(val, n)?,
                (false, "extra") => cfg.extra = parse_int(val, n)?,
                (false, "tries") => cfg.tries = parse_int(val, n)?,
                (true, "tier") => cfg.initrd.tier = parse_tier(&unquote(val, n)?, n)?,
                (true, "template") => cfg.initrd.template = parse_array(val, n)?,
                (true, "microcode") => cfg.initrd.microcode = parse_microcode(&unquote(val, n)?, n)?,
                (true, k) => return Err(format!("line {n}: unknown key {k:?} in [initrd]")),
                (false, k) => return Err(format!("line {n}: unknown key {k:?}")),
            }
        }

        if cfg.initrd.tier == InitrdTier::Host && cfg.initrd.template.is_empty() {
            return Err("initrd tier is \"host\" but [initrd] template is empty".to_string());
        }
        if cfg.boot_root.as_os_str().is_empty() {
            return Err("boot_root must not be empty".to_string());
        }
        Ok(cfg)
    }
}

fn unquote(val: &str, n: usize) -> Result<String, String> {
    val.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::to_string)
        .ok_or_else(|| format!("line {n}: expected a quoted string, got {val:?}"))
}

fn parse_int<T: std::str::FromStr>(val: &str, n: usize) -> Result<T, String> {
    val.parse().map_err(|_| format!("line {n}: expected an integer, got {val:?}"))
}

fn parse_bool(val: &str, n: usize) -> Result<bool, String> {
    match val {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!("line {n}: expected true or false, got {other:?}")),
    }
}

fn parse_tier(s: &str, n: usize) -> Result<InitrdTier, String> {
    match s {
        "none" => Ok(InitrdTier::None),
        "host" => Ok(InitrdTier::Host),
        "thin" => Ok(InitrdTier::Thin),
        other => Err(format!("line {n}: unknown initrd tier {other:?} (none|host|thin)")),
    }
}

fn parse_microcode(s: &str, n: usize) -> Result<bool, String> {
    match s {
        "early" => Ok(true),
        "none" => Ok(false),
        other => Err(format!("line {n}: unknown microcode mode {other:?} (early|none)")),
    }
}

/// A single-line array of quoted strings: `["a", "b"]`. No nested arrays and no
/// commas inside elements -- generator args do not need them.
fn parse_array(val: &str, n: usize) -> Result<Vec<String>, String> {
    let inner = val
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| format!("line {n}: expected an array [..], got {val:?}"))?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    inner.split(',').map(|e| unquote(e.trim(), n)).collect()
}

/// A kernel command line read from `/etc/kernel/cmdline`, as kernel-install
/// reads it: `#` lines dropped, the rest joined with single spaces. None when
/// nothing is left.
pub fn parse_kernel_cmdline(text: &str) -> Option<String> {
    let args: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
        .collect();
    (!args.is_empty()).then(|| args.join(" "))
}
