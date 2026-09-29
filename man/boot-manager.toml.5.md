---
title: BOOT-MANAGER.TOML
section: 5
date: 2026-08-08
footer: boot-manager
header: File Formats
---

# NAME

boot-manager.toml - configuration for boot-manager(8)

# SYNOPSIS

*/etc/boot-manager.toml*

# DESCRIPTION

This file configures boot-manager(8). It is the whole configuration surface:
the kernel package's post-transaction trigger runs `boot-manager update` with
no arguments, so every knob a system needs is set here and nowhere else.

The file is optional at its default location: a system with no
*/etc/boot-manager.toml* runs entirely on the defaults below. A file named
explicitly with `boot-manager update --config`, however, must exist.

Every setting has a default except *entry_token* and *cmdline*, which fall back
to the kernel-install(8) locations at run time -- but not offline; see
**COMPOSE-TIME USE** below.

# SYNTAX

A small TOML subset, parsed without a TOML library:

- *key* = *value* lines, one per line, in the top-level section or in
    \[*initrd*].
- Values are double-quoted strings, bare integers, or a single-line array of
    double-quoted strings.
- Only `[initrd]` exists as a section; everything before it is top-level.
- Comments are full-line only, starting with `#`. A `#` inside a value is part
    of the value -- kernel command lines may contain one.
- Blank lines are ignored.

An unknown key, an unknown section, a malformed value or an unquoted string is
a parse error and `update` stops. A typo in boot configuration should fail
loudly rather than silently drop a setting.

# SETTINGS

## Top level

`boot_root` *path*
:   $BOOT: the mounted EFI system partition, or the ext4 */boot* on an XBOOTLDR
    split. Boot entries are written under *\<boot_root\>/loader/entries/*, and each
    kept kernel's image and initrd under *\<boot_root\>/\<entry_token\>/\<kver\>/*.
    Must not be empty. Default: */boot*.

`entry_token` *string*
:   Namespaces this machine's entries and on-$BOOT kernel directories; the
    kernel-install(8) entry token, usually the machine ID. When unset, `update`
    reads */etc/machine-id* at run time. No default.

`cmdline` *string*
:   The kernel command line, emitted as the *options* line of every entry
    written. When unset, `update` reads */etc/kernel/cmdline* at run time the
    way kernel-install(8) does: lines starting with `#` are dropped and the
    rest joined with single spaces. No default.

`timeout` *integer*
:   Menu timeout in seconds, written to *\<boot_root\>/loader/loader.conf*.
    Only the *default* and *timeout* lines of that file are `boot-manager`'s;
    any other line an administrator adds is kept.
    Default: `5`.

`extra` *integer*
:   How many *additional* previously booted kernels to keep per kernel type,
    beyond the mandatory set (running, last known good, each type's tip, a
    not-yet-booted update). `0` keeps only the mandatory set. Default: `3`.

`tries` *integer*
:   systemd-boot boot-counting attempts stamped into a new kernel's entry
    filename, as *\<token\>-\<kver\>+\<tries\>.conf*. systemd-boot spends one per
    attempt by renaming the file, and a kernel that never reaches
    *boot-complete.target* within them is sorted to the end of the menu. The
    count also bounds how often `update` arms an unproven tip as the one-shot
    entry: a spent counter is not armed again. It does not demote a saved
    default, which is why `boot-manager` never saves an unproven one.
    `0` disables counting and writes the plain name: the right setting for a
    boot loader that does not implement it, which today is every loader except
    systemd-boot. Success markers do not depend on this either way -- they are
    written to *\<state\>/booted/* by
    *boot-manager-report-booted.service*, which pulls *boot-complete.target* in
    on its own where no loader has. Default: `3`.

## \[initrd]

`tier` *string*
:   Which initrd strategy `update` drives. One of:

    `none`
    :   No initrd. Entries carry no *initrd* line and firmware boots the kernel
        directly. Correct when the kernel can reach and mount its root filesystem
        unaided. This is the default.

    `host`
    :   Generate an initrd on this machine by running *template*.

    `thin`
    :   Reserved; not implemented yet, and selecting it is an error.

`template` *array of strings*
:   The generator command line for tier `host`, as an argv rather than a shell
    string. Required, and rejected as empty, when the tier is `host`; ignored
    otherwise. These placeholders are substituted per kernel:

    `{kver}`
    :   The kernel version being generated for.

    `{modules_dir}`
    :   That kernel's materialized module tree, as boot-manager serves it, at a
        path ending in *lib/modules/\<kver\>* -- the shape dracut's
        `--kmoddir` insists on.

    `{output}`
    :   Where the generated initrd must be written. A template that omits this
        placeholder produces nothing and is reported as an error.

    `{sysroot}`
    :   The root filesystem the initrd is for: */* on a running system, the
        `--sysroot` of an `update --offline` pass. Pass it to a generator that
        takes one (dracut's `--sysroot`) so its modules, rules and
        configuration come from that system rather than from whatever machine
        runs the pass.

    `boot-manager` carries no knowledge of any particular generator: dracut,
    mkinitcpio or a bespoke script all drop in here, and choosing the flags --
    including whether to bundle early microcode -- is the template's business.
    Generated initrds are cached under */var/lib/boot-manager/initrds/\<kver\>/*
    and keyed by (*kver*, *template*), so changing this line regenerates and
    reaps what it supersedes. The key is taken before substitution, so a
    compose-time pass and the composed system's own passes share it.

# COMPOSE-TIME USE

`boot-manager update --offline` composes a bootable image rather than updating
the running system, and there *entry_token* and *cmdline* are **required**. The
run-time fallbacks are deliberately refused: the build host's
*/etc/machine-id* and */etc/kernel/cmdline* are not the image's, and a silent
fallback would bake the builder's identity and root device into somebody else's
image. An image builder knows both values, so it must say so.

Tier `host` works offline: the compose pass reads the kernel's module tree
out of its image for the generator and removes it when the pass ends. A
*template* that names `{sysroot}` then needs `update --sysroot`, since */* is
the build host rather than the image; `boot-manager` refuses the pass without
it.

*boot_root* should likewise point into the tree being composed, as should
`--usr` and `--state`.

# EXAMPLES

An atomic system whose kernel needs no initrd -- the shortest useful file:

```toml
boot_root = "/boot"
timeout   = 3
extra     = 1

[initrd]
tier = "none"
```

A conventional system generating initrds with dracut, keeping more history:

```toml
boot_root = "/boot"
cmdline   = "root=LABEL=root ro quiet"
timeout   = 5
extra     = 3

[initrd]
tier     = "host"
template = ["dracut", "--kmoddir", "{modules_dir}", "{output}", "{kver}"]
```

*template* must be a single-line array; there is no line continuation.

An image being composed, where both identity values are explicit:

```toml
boot_root   = "/boot"
entry_token = "0a1b2c3d4e5f60718293a4b5c6d7e8f9"
cmdline     = "root=PARTLABEL=root ro"
timeout     = 3
extra       = 0

[initrd]
tier = "none"
```

A system installed onto hardware whose storage driver is a module, generating
a generic initrd with dracut both at install time and on every later update:

```toml
boot_root   = "/boot"
entry_token = "0a1b2c3d4e5f60718293a4b5c6d7e8f9"
timeout     = 3
extra       = 1

[initrd]
tier     = "host"
template = ["dracut", "--sysroot", "{sysroot}", "--kmoddir", "{modules_dir}", "--no-hostonly", "--force", "{output}", "{kver}"]
```

# FILES

*/etc/boot-manager.toml*
:   This file.

*/etc/machine-id*
:   Fallback for *entry_token*.

*/etc/kernel/cmdline*
:   Fallback for *cmdline*.

# SEE ALSO

boot-manager(8), machine-id(5), kernel-install(8), systemd-boot(7), dracut(8)

# AUTHOR

Auke Kok \<sofar@foo-projects.org\>
