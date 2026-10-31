# Security posture

`boot-manager` runs as root and decides what the machine boots next. It owns the
ESP, its own `/var` cache, and the mounts that serve `/lib/modules/<kver>`. This
is what it trusts, what it refuses to do, and where the sharp edges are.

## Nothing it reads is attacker-supplied

Unlike a tool that consumes a config drive or the network, every input here is
already privileged:

| Input | Written by | Trust |
|---|---|---|
| `/usr/lib/kernels/<kver>.{erofs,meta,devel.erofs}`, `default-<type>` | the kernel package or the composer | signed erofs `/usr` (atomic) or the package DB (FHS) |
| `/etc/boot-manager.toml` | the image / the operator | root-owned |
| `/var/lib/boot-manager` | boot-manager itself | root-owned, 0755 |
| `$BOOT` (`/boot`) | boot-manager and the loader | FAT: no ownership at all |
| `/proc/sys/kernel/osrelease` | the kernel | authoritative |

**Anything that can write `/usr/lib/kernels` already owns the next boot**, with
or without this tool. So the interesting question is not whether input can
escalate -- it starts privileged -- but what a defect costs. It costs the
ability to boot, which is why most of what follows is about not bricking the
machine.

Two things follow from the table. There is no privileged-to-unprivileged
boundary inside boot-manager: no setuid bit, no socket, no D-Bus, no network,
and nothing it writes is consumed by a less-privileged reader. And the config is
code: the host initrd tier's `template` is an argv executed as root, so write
access to `/etc/boot-manager.toml` is root access, deliberately and by design.

## The cached copy is not verified yet

This is the one real gap, and it is the price of the copy-out model.

`/usr` carries an integrity umbrella -- a signed erofs slice on an atomic
system, the package database on an FHS one. `import` copies `<kver>.erofs` out
of `/usr` into `/var/lib/boot-manager/kernels/<kver>/image.erofs`, and **the
umbrella does not come with it**. From that moment the only thing vouching for
those bytes is that `/var` is root-owned. `KernelArtifacts` already carries the
optional detached `<kver>.erofs.sig` that `docs/KERNEL-PACKAGE-CONTRACT.md`
section 5 defines, `usr_source` discovers it -- and nothing verifies it. It is
not even copied into the cache, so implementing verification means importing the
signature alongside the image first.

Two things bound the damage today, and neither is a substitute:

- `vmlinuz` is copied out of that image onto the ESP, and it is Secure
  Boot-signed as usual. Firmware rejects a tampered kernel on a Secure Boot
  system regardless of what boot-manager thinks of it.
- Module signature enforcement applies to whatever the image contains, exactly
  as it does to any other module tree. boot-manager provides the overlay's
  writable upper layer; it does not change module-signing policy, and a
  locally-built module still needs MOK signing under Secure Boot.

With Secure Boot off, an offline attacker who can rewrite `/var` gets the same
thing an offline attacker who can rewrite `/boot` gets. Verifying before mount
is tracked in `STATUS.toml`.

## Availability is the security property

A kernel manager's characteristic failure is leaving a machine with nothing it
can boot -- and on an image that locks root, that is unrecoverable without the
hypervisor console. Every one of these is implemented:

- **GC is refused when the running kernel is unknown.** The pass ensures the
  keep-set and reaps nothing (`UpdateReport::gc_skipped`). A half-identified
  system never deletes its own fallback.
- **The running kernel is always kept**, and the previously good one is kept
  until a *new* boot has proven itself: a kernel becomes "last good" only once
  `report-booted` writes its marker, and that unit runs after
  `boot-complete.target`. Success gates demotion.
- **A malformed `.meta` or a malformed config aborts the pass before the reap.**
  Parsing happens while building the candidate set, so a bad sidecar leaves the
  previous menu intact rather than reaping against a truncated view. Unknown
  keys in the config are errors for the same reason -- a typo in boot config
  should fail loudly, not silently drop a setting.
- **Boot-critical files are written atomically**: staged in the same directory,
  fsynced, renamed over the target, parent directory fsynced. `loader.conf`, the
  BLS entries, the success markers, the kernel and initrd copies on `$BOOT`,
  the cached images and generated initrds can be stale or new after a crash,
  never torn -- which matters because every copy is skipped once it exists.
  A generator writes to a staging name and is published only on success. On
  FAT that rename is the strongest primitive available.
- **A lost bless rename is repaired.** systemd-boot spends a boot-counting try
  by renaming the entry on the ESP; if the rename that clears the counter is
  lost -- FAT, unclean shutdown -- the loader keeps counting down a kernel that
  boots perfectly well and eventually demotes it. The success marker lives on
  the root filesystem and is durable, so `ensure` redoes the rename for any
  kernel the journal vouches for.
- **The saved default is never clobbered.** A user's `d` at the menu lands in
  `LoaderEntryDefault`, the same variable boot-manager seeds; a default that
  does not match boot-manager's own record is left alone until the entry it
  names is reaped, and one naming another OS's entry is left alone for good.
- **The saved default never names an unproven kernel.** systemd-boot boots the
  saved default even after its boot counter is spent, so a default on a kernel
  that panics loops the machine. The default follows only kernels that have
  booted; a new tip is tried through the one-shot entry, which falls back to
  the saved default by itself when the tip fails (DESIGN.md 6.3).

The failure worth naming, because it happened: if `report-booted` never runs,
nothing is ever marked good, the keep-set collapses to running-plus-tip, and an
upgrade reaps the only fallback -- with the configured retention showing 3.
Fixed 2026-08-26 (the unit was installed into a target systemd does not reach by
default); the class is what matters. Retention is only as good as the marker
that feeds it.

Recovery on a locked-root image is the same path `instance-setup` documents: the
sd-boot menu -- pick the older entry boot-manager kept, or edit the cmdline --
plus the hypervisor console. boot-manager ships no break-glass of its own; its
contribution to recovery *is* the fallback entry.

## A kver becomes a path everywhere

`<kver>` comes off filenames in `/usr/lib/kernels`, off directory names in the
cache, off `/proc`, and off `report-booted`'s argv, and every backend turns it
into a path component, an overlay mount option and BLS entry lines.
`kernel::valid_kver` is an allowlist: 1 to 255 bytes of `[A-Za-z0-9._+~-]`,
and not `.` or `..` -- no separator, no `,` or `:` to add overlay options or
layers, no whitespace or newline to add entry keys -- and no `+N` or `+N-M`
tail, which an entry filename would read as a boot counter. Both listers skip (with a
warning) a name that fails it, so a bad name never becomes a candidate; the
cache, the journal, the initrd cache and `UsrKernelSource::artifacts` guard
with it again on the way in.

Symlinks are read narrowly: a `default-<type>` tip contributes only its target's
`file_name` minus `.erofs`, so a link pointing anywhere at all cannot redirect a
read or a write, and the resulting kver matters only if it matches a kernel
already discovered by listing. boot-manager never writes or deletes under
`/usr`.

## What it executes, and as whom

`mount`, `umount`, `bootctl`, `fsck.erofs`, and the host tier's configured
generator -- all spawned as argv, never through a shell, all as root, all
resolved through `PATH`. boot-manager is already root when it does this, so this
crosses no boundary; it does mean the tool must never be exec'd from an
environment whose `PATH` someone else controls. The shipped units set no `PATH`
of their own and inherit systemd's.

Mount option strings are not escaped: `lowerdir=`/`upperdir=`/`workdir=` are
joined from paths boot-manager generated under `--state`. The components it
adds, kvers included, are comma- and space-free (guaranteed by
`kernel::valid_kver`); an operator who points `--state` at a directory
containing a comma gets a failed mount, not an injected filesystem option.

The units are not sandboxed, and one of them cannot be.
`boot-manager-modules.service` exists to place a mount in the host's mount
namespace (`MountFlags=shared`) before udev coldplug -- namespacing it away from
the host would defeat its only job. `boot-manager-update.service` writes the ESP
and `/var` and could carry a scoped `ProtectSystem=`; it does not today.

## The boot menu is unsigned, and that is the loader's model

boot-manager writes BLS Type 1 entries: a `.conf` file on FAT whose `options`
line is the kernel command line in plain text. Anyone who can write the ESP can
rewrite that cmdline, and with sd-boot's editor enabled anyone at the console
can override it for one boot. Both already imply control of the machine, and
neither is something an entry writer can fix.

The fix is a different artifact, not a different writer: a UKI (BLS Type 2) puts
kernel, initrd and cmdline inside one Secure Boot-signed PE image. That is what
the atomic slice consumer boots, built by compose-disk. A UKI-aware `EspWriter`
mode is `docs/DESIGN.md` section 9 -- planned, not implemented. Until then, an
image that needs an authenticated cmdline must not rely on the Type 1 entries
this tool writes.

boot-manager also does not choose how `$BOOT` is mounted. An image should mount
it root-only and `nosuid,nodev,noexec`, which is what systemd's gpt-auto
generator does by default.

## Attack surface, deliberately small

No `unsafe` in the crate. One direct dependency (`rustix`, for `fsync` on a
directory fd and the `statx` mount probe), seven crates in the whole lock file
counting transitive and Windows-only ones. No async runtime, no TLS, no HTTP, no
serde. Both config formats -- the `.meta` sidecar and `boot-manager.toml` -- are
hand-written parsers over a deliberately tiny subset, and both are total: no
input path indexes, unwraps or panics, and malformed input becomes an `Err` that
fails the pass before it writes anything. Release builds are `panic = "abort"`.

## Reporting

This is pre-release software. Report suspected vulnerabilities privately rather
than opening a public issue: Auke Kok <sofar@foo-projects.org>. Include the
command, the `/usr/lib/kernels` and `/var/lib/boot-manager` layout that
reproduces it, and `-v` output if you have it.

In scope:

- Any state in which a reap leaves no bootable kernel, or removes the running
  one.
- Mounting or booting bytes that failed -- or should have failed --
  verification.
- A path that escapes `--state`, `--usr`, `boot_root`, or writes under `/usr`.
- A torn `loader.conf`, BLS entry, success marker, kernel or initrd copy after
  a crash.

Out of scope:

- Anyone who can already write `/usr/lib/kernels`, `/etc/boot-manager.toml` or
  `/var/lib/boot-manager`, or attach the disk. Those are root.
- Secure Boot, module signing, and sd-boot's editor. boot-manager consumes those
  policies; it does not set them, and an `editor no` in `loader.conf` survives
  its rewrites (it owns only the `default`, `timeout` and `logo-text` lines).
- erofs, overlayfs, `mount(8)` and `fsck.erofs` defects -- report those
  upstream.
