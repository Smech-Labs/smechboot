---
title: BOOT-MANAGER
section: 8
date: 2026-08-08
footer: boot-manager
header: System Administration
---

# NAME

boot-manager - kernel and boot-entry custody for atomic, slice-based systems

# SYNOPSIS

`boot-manager update` \[*options*]

`boot-manager mount-modules` \[*options*]

`boot-manager report-booted` \[*kver*] \[*options*]

`boot-manager` \[`--help` | `--version`]

# DESCRIPTION

`boot-manager` owns which kernels a system can boot, and the boot menu that
offers them. It keeps, per kernel type: the running kernel, the previously
successfully booted kernel, up to *extra* older booted kernels, a
not-yet-booted update, and the current version of each installed kernel
package -- together with the matching */lib/modules/\<kver\>* for every one of
them.

*/usr* is a read-only source. Rather than reaping kernels in place, which a
sealed signed image does not permit, `boot-manager` copies each kept kernel out
of */usr/lib/kernels* into its own durable cache under
*/var/lib/boot-manager*, mirrors the keep-set onto the ESP as Boot Loader
Specification Type 1 entries, and reaps that cache. */usr* is never written to.

A kernel in the menu is a promise that it will boot, so every kept kernel is
made fully resident: its image is mounted read-only and a writable overlay is
stacked over its module tree, leaving room for locally built (DKMS) modules
without breaking the signed base.

Configuration comes entirely from boot-manager.toml(5), because the kernel
package's post-transaction trigger invokes `boot-manager update` with no
arguments.

# COMMANDS

`update`
:   The reconcile pass. Rolls the boot menu to the keep-set: imports each kept
    kernel from */usr* into the cache, materializes it, resolves its initrd,
    writes its boot entry, then reaps everything outside the keep-set from both
    the ESP and the cache. Idempotent. This is what a kernel package calls after
    installing or removing a kernel, by way of the
    *boot-manager-update.service* unit -- the unit is where the ESP and cache
    mounts this pass writes to are named, which a package trigger has no way to
    express.

    Reaping is refused outright when the running kernel cannot be determined: the
    keep-set is still ensured, nothing is removed, and the report says so.

    The pass also keeps the loader's saved default current. The saved default
    is firmware state that a user can also set from the menu (the `d` key), so
    `boot-manager` moves it only when it is the one who put it there: it seeds
    an unset default, repairs one naming a reaped entry, and advances its own
    earlier seed as newer kernels prove themselves -- but a default a user
    picked is left alone for as long as the entry exists, and one naming an
    entry that is not boot-manager's (another operating system's) is never
    touched. See
    */var/lib/boot-manager/default-seeded* under FILES.

    The saved default only ever names a kernel that has booted successfully.
    A tip that has not is set as the loader's one-shot entry instead, so the
    next boot tries it once and the one after falls back to the saved default
    if it failed. The one-shot is left unset for a tip whose boot counter is
    spent, and while a user's own pick is the default.

`mount-modules`
:   Serve the running kernel's modules at */lib/modules/\<kver\>*. `update`
    materializes kernels with mounts, and mounts do not survive a reboot, so
    without this the tree is empty on a fresh boot and every modprobe(8), every
    udev MODALIAS hotplug and every in-kernel request_module fails. Run once per
    boot, early, from the *boot-manager-modules.service* unit. Idempotent.

`report-booted` *kver*
:   Mark *kver* (default: the running kernel) as having booted successfully. The
    marker is what makes a kernel eligible as the last-known-good fallback, so it
    must be recorded only after the boot is assessed good. The
    *boot-manager-report-booted.service* unit runs it after
    `boot-complete.target`, which systemd reaches only once boot assessment has
    passed -- see systemd.special(7).

    Once the marker is written the saved default is reconsidered by the same
    rules `update` applies, so a tip that has just proven itself becomes the
    default now rather than at the next kernel install. Nothing is copied,
    reaped or armed as a one-shot. The marker is written first: a failure to
    update the default still leaves the kernel marked good.

# OPTIONS

## Global

`-v`, `--verbose`
:   Trace what is being done: every kernel found in the cache and in */usr*, the
    running kernel and the per-type tips, why each kernel is kept or reaped, and
    each copy, mount, extraction, initrd generation, ESP write and external
    command as it happens. The trace goes to standard error, leaving the report
    on standard output unchanged. Accepted anywhere in the command line, before
    or after the subcommand. There is one level; there is no `-vv`.

`-h`, `--help`
:   Print usage and exit.

`-V`, `--version`
:   Print the version and exit.

## update

`--config` *path*
:   Configuration file. Defaults to */etc/boot-manager.toml*. A missing default
    is not an error (all settings take their defaults); a missing file named
    explicitly here is.

`--state` *dir*
:   State directory: the kernel cache, generated initrds and boot markers.
    Defaults to */var/lib/boot-manager*.

`--usr` *dir*
:   Kernel source directory. Defaults to */usr/lib/kernels*.

`--offline`
:   The image-build pass, for composing a bootable image rather than updating a
    running system. There is no running kernel, so the keep-set is ensured and
    nothing is reaped; and the kernel is read out of its image with
    fsck.erofs(1) instead of being loop-mounted, which an unprivileged image
    composer running in a user namespace cannot do.

    Point `--usr`, `--state` and the configuration's *boot_root* into the tree
    being composed. Both *entry_token* and *cmdline* must be set in the
    configuration: offline there is no fallback to */etc/machine-id* and
    */etc/kernel/cmdline*, which would bake the build host's identity and root
    device into somebody else's image.

    With tier `none` only *vmlinuz* is read out of the image. With tier
    `host` the kernel's module tree is read out as well, for the generator to
    build from, and removed again when the pass ends: it stands in for the
    module mount a running system gets, and would otherwise sit uncompressed
    in the image beside the kernel image it came from. The generated initrd
    stays cached under `--state`, so the composed system's first `update`
    reuses it rather than generating again.

`--sysroot` *dir*
:   The root filesystem the pass is for, substituted for `{sysroot}` in the
    initrd *template*. Defaults to */*. With `--offline`, a template that
    names `{sysroot}` requires it: */* is then the build host, and an initrd
    generated from the build host's own tooling and configuration is an
    initrd for the wrong system. The pass is refused before it starts.

## mount-modules

`--state` *dir*
:   State directory. Defaults to */var/lib/boot-manager*.

`--modules-root` *dir*
:   Where the module tree is served. Defaults to */lib/modules*.

## report-booted

`--config` *path*
:   Configuration file, as for `update`; its *entry_token* names the saved
    default's entries.

`--state` *dir*
:   State directory. Defaults to */var/lib/boot-manager*.

`--usr` *dir*
:   Kernel source directory, read for the per-type tips. Defaults to
    */usr/lib/kernels*.

# EXIT STATUS

`0`
:   Success.

`1`
:   Failure; the reason is printed to standard error. A pass that could not
    determine the running kernel and therefore skipped reaping is **not** a
    failure: it succeeds and says what it skipped.

# FILES

*/etc/boot-manager.toml*
:   Configuration; see boot-manager.toml(5).

*/usr/lib/kernels/*
:   Kernel source, installed by the kernel package: one *\<kver\>.erofs* image, its
    *\<kver\>.meta* sidecar, an optional *\<kver\>.erofs.sig* and
    *\<kver\>.devel.erofs*, and a *default-\<type\>* symlink naming each type's
    current tip. Read-only to `boot-manager`.

*/var/lib/boot-manager/kernels/\<kver\>/*
:   The copied-out image and its mount points -- the durable cache that lets a
    kept kernel outlive the */usr* it came from.

*/var/lib/boot-manager/kernels/\<kver\>/tree/lib/modules/\<kver\>*
:   A symlink to that kernel's module tree, handed to the initrd generator as
    `{modules_dir}`.

*/var/lib/boot-manager/initrds/\<kver\>/*
:   Host-generated initrds, keyed by an inputs hash.

*/var/lib/boot-manager/booted/\<kver\>*
:   Successful-boot markers written by `boot-manager report-booted`.

*/var/lib/boot-manager/default-seeded*
:   The kver `boot-manager` last wrote as the loader's saved default. A user's
    menu pick lands in the same firmware variable, so this record is what tells
    the two apart: a saved default still matching it follows the tip as the tip
    moves, one that differs is a deliberate pick and is left alone.

*$BOOT/loader/entries/\<token\>-\<kver\>.conf*
:   The boot entries written per kept kernel, with the kernel and initrd copies
    under *$BOOT/\<token\>/\<kver\>/*.

*/usr/lib/systemd/system/boot-manager-update.service*
:   Runs `update` on demand, started by whatever installed a kernel. Not
    enabled: it has no *[Install]* section and nothing runs it at boot.

*/usr/lib/systemd/system/boot-manager-modules.service*
:   Runs `mount-modules` early in every boot.

*/usr/lib/systemd/system/boot-manager-report-booted.service*
:   Runs `report-booted` once the boot is assessed good.

# EXAMPLES

Reconcile the menu after a kernel package transaction, showing the work:

```
boot-manager update -v
```

Seed a freshly composed image so it boots itself:

```
boot-manager update --offline \
    --config image/etc/boot-manager.toml \
    --usr    image/usr/lib/kernels \
    --state  image/var/lib/boot-manager
```

Install onto a mounted target whose storage needs an initrd, with a
*template* that names `{sysroot}`:

```
boot-manager update --offline \
    --config  /mnt/etc/boot-manager.toml \
    --usr     /mnt/usr/lib/kernels \
    --state   /mnt/var/lib/boot-manager \
    --sysroot /mnt
```

# SEE ALSO

boot-manager.toml(5), bootctl(1), systemd-boot(7), systemd.special(7),
kernel-install(8), depmod(8), fsck.erofs(1)

The design and the kernel-package contract ship as *docs/DESIGN.md* and
*docs/KERNEL-PACKAGE-CONTRACT.md* in the source tree.

# AUTHOR

Auke Kok \<sofar@foo-projects.org\>
