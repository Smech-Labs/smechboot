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

This file configures boot-manager(8), and it's the whole configuration
surface. The kernel package's post-transaction trigger runs
`boot-manager update` with no arguments, so every knob a system needs is set
here and nowhere else.

## Do I need one?

Not necessarily. A system with no */etc/boot-manager.toml* runs entirely on
the defaults below. A file you name explicitly with
`boot-manager update --config` is different: that one must exist.

Every setting has a default except *entry_token* and *cmdline*. Those two
fall back to the kernel-install(8) locations at run time -- but not offline.
See COMPOSE-TIME USE, below.

# SYNTAX

It's a small subset of TOML, parsed without a TOML library:

- *key* = *value* lines, one per line, at the top level or in \[*initrd*].
- Values are double-quoted strings, bare integers, or a single-line array of
    double-quoted strings. An array element can't contain a comma.
- `[initrd]` is the only section. Everything before it is top-level.
- A `#` starts a comment, on a line of its own or after a value. A `#` inside
    a quoted string is part of the string -- kernel command lines may contain
    one.
- Blank lines are ignored.

An unknown key, an unknown section, a malformed value, an unquoted string or
stray text after a value is a parse error, and `update` stops. That's
deliberate. A typo in boot configuration should fail loudly, not quietly drop
a setting.

# SETTINGS

## Top level

`boot_root` *path*
:   $BOOT: the mounted EFI system partition, or the ext4 */boot* on an
    XBOOTLDR split. Boot entries are written under
    *\<boot_root\>/loader/entries/*, and each kept kernel's image and initrd
    under *\<boot_root\>/\<entry_token\>/\<kver\>/*. Must not be empty.
    Default: */boot*.

`entry_token` *string*
:   Namespaces this machine's entries and its kernel directories on $BOOT.
    It's the kernel-install(8) entry token, usually the machine ID. When
    unset, `update` reads */etc/machine-id* at run time. No default.

`cmdline` *string*
:   The kernel command line, written as the *options* line of every entry.
    When unset, `update` reads */etc/kernel/cmdline* at run time, the way
    kernel-install(8) does: lines starting with `#` are dropped, and the rest
    is joined with single spaces. No default.

`timeout` *integer*
:   Menu timeout in seconds, written to *\<boot_root\>/loader/loader.conf*.
    Only the *default*, *timeout* and *logo-text* lines of that file belong
    to `boot-manager`. Any other line an administrator adds is kept. With
    `logo_text` on, this is how long systemd-boot waits for Esc under the
    firmware logo; with it off, how long the menu counts down. Default: `2`.

`logo_text` *boolean*
:   `true` or `false`; TOML has no other boolean, so `yes`, `on` and `1` are
    errors here. Written to *loader.conf* as *logo-text yes* or *logo-text
    no*. When on, systemd-boot keeps the menu hidden, draws the title of the
    entry it's about to boot under the firmware logo, and waits `timeout`
    seconds for Esc. With `timeout = 0` it draws the title and boots after
    about 100 ms, too short for anyone to open the menu. When off, the menu
    is shown for `timeout` seconds. Default: `true`. See "How do I hide or
    show the boot menu?" below.

`extra` *integer*
:   How many *additional* previously booted kernels to keep per kernel type,
    on top of the mandatory set: the running kernel, the last known good one,
    each type's tip, and a not-yet-booted update. `0` keeps only the
    mandatory set. Default: `1`. This is a ceiling: when the ESP has no
    room for a new kernel, `update` gives up these extra kernels, oldest
    first, until it fits, and reports them as *squeezed*.

`tries` *integer*
:   systemd-boot boot-counting attempts, stamped into the entry filename of a
    kernel that hasn't booted successfully yet, as
    *\<token\>-\<kver\>+\<tries\>.conf*. Default: `3`. See
    "How does boot counting fit in?" below.

## \[initrd]

`tier` *string*
:   Which initrd strategy `update` drives: `none`, `host` or `thin`. Default:
    `none`. See "Which tier do I want?" below.

`template` *array of strings*
:   The generator command line for tier `host`, as an argv, not a shell
    string. Required, and rejected when empty, if the tier is `host`. Ignored
    otherwise. See "Writing a template" below.

`microcode` *string*
:   `early` or `none`. Default: `early`. With `early`, every entry's initrd
    starts with an uncompressed cpio holding the CPU microcode found under
    *\<sysroot\>/usr/lib/firmware/intel-ucode* and *amd-ucode*, whatever the
    tier. See "Where does microcode come from?" below.

## Which tier do I want?

If your kernel can find and mount its root filesystem on its own, you don't
need an initrd at all, and you want `none`. If the storage driver is a
module, you need one, and you want `host`.

`none`
:   No initrd. Entries carry no *initrd* line, and firmware boots the kernel
    directly. This is the default. With early microcode, the entry does get
    an *initrd* line, and the initrd is the microcode cpio alone.

`host`
:   Generate an initrd on this machine, by running *template*.

`thin`
:   Reserved. Not implemented yet, and selecting it is an error.

## Writing a template

`boot-manager` knows nothing about any particular generator. dracut,
mkinitcpio or a script of your own all drop in here. Choosing the flags is
the template's business. Leave early microcode out of them, though
(dracut's `--no-early-microcode`): `boot-manager` puts its own in front, and
a second copy only costs space.

These placeholders are substituted per kernel:

- `{kver}`: the kernel version being generated for.
- `{modules_dir}`: that kernel's materialized module tree, as `boot-manager`
    serves it, at a path ending in *lib/modules/\<kver\>*. That's the shape
    dracut's `--kmoddir` insists on.
- `{output}`: where the generated initrd must be written. A template that
    leaves this out produces nothing, and that's reported as an error.
- `{sysroot}`: the root filesystem the initrd is for. That's */* on a
    running system, and the `--sysroot` of an `update --offline` pass. Hand it
    to a generator that takes one (dracut's `--sysroot`), so its modules,
    rules and configuration come from that system, not from whatever machine
    runs the pass.

Generated initrds are cached under */var/lib/boot-manager/initrds/\<kver\>/*,
keyed by (*kver*, *template*), plus the modules built locally for that
kernel (DKMS) when there are any. Change the template, or install or rebuild
a DKMS module, and the next pass regenerates and reaps what it superseded. A kernel's directory goes when the
kernel is reaped, and so does any left by a kernel that's no longer kept. The
key is taken before substitution, so a compose-time pass and the composed
system's own passes share it.

The key doesn't cover the generator itself. Upgrade dracut, or edit its
configuration under */etc/dracut.conf.d*, and every kept kernel goes on
booting the initrd it already has. Run `boot-manager update
--regenerate-initrd` to rebuild them all with what is installed now; see
boot-manager(8).

## Where does microcode come from?

From whatever packages put in *\<sysroot\>/usr/lib/firmware/intel-ucode* and
*amd-ucode*. Every Intel image goes into *kernel/x86/microcode/GenuineIntel.bin*
and every AMD container into *AuthenticAMD.bin*, and the kernel picks out the
one for the CPU it's running on. All of them, not just this machine's: a
disk moves between machines, and an image is composed for machines nobody
has seen yet.

The cpio goes in front of the tier's initrd, and with tier `none` it is the
whole initrd. The kernel finds no */init* in it and mounts root itself, the
same way it would with no initrd at all.

Nothing is installed? Then nothing is prepended, and the entry is what the
tier alone makes. The combined initrd is cached under
*/var/lib/boot-manager/initrds/\<kver\>/ucode/*, keyed by the tier's key and
the microcode bytes, so a microcode package update reaches every kept
kernel's entry on the next `update`.

## How does boot counting fit in?

systemd-boot spends one of the *tries* per attempt by renaming the entry
file. A kernel that never reaches *boot-complete.target* within them is
sorted to the end of the menu. The count also bounds how often `update` arms
an unproven tip as the one-shot entry: once the counter is spent, it isn't
armed again.

It doesn't demote a saved default, though. That's why `boot-manager` never
saves an unproven kernel as the default in the first place.

Set `tries = 0` to turn counting off and write the plain entry name. That's
the right setting for a boot loader that doesn't implement counting, which
today is every loader except systemd-boot. Success markers don't depend on
it either way. They're written to *\<state\>/booted/* by
*boot-manager-report-booted.service*, which pulls in *boot-complete.target*
on its own where no loader has.

## How do I hide or show the boot menu?

It's hidden by default: `logo_text` on with `timeout = 2`. systemd-boot
doesn't show the menu. It puts
"Booting \<title\>..." and "Press Esc to open the boot loader menu" under
the firmware logo, waits `timeout` seconds, and boots. Esc in that time
opens the menu, which then waits for you instead of counting down. On a machine with no screen, only a serial console, nothing
is drawn but the wait is the same. Esc may not get through a serial line on
its own, so press Space there instead.

For a longer or shorter wait, set `timeout` to the number of seconds you
want and run `boot-manager update`, or wait for the next kernel update,
which runs it for you. To show the menu instead, set `logo_text = false`;
it then counts down from `timeout`. To go back, remove the `logo_text` line.

To see the menu on the next boot only, without changing anything:

```
systemctl reboot --boot-loader-menu=30
```

Things that get in the way:

- `bootctl set-timeout` stores a timeout in an EFI variable, and that
  overrides *loader.conf*. `boot-manager` doesn't touch it. If your setting
  seems to be ignored, `bootctl set-timeout ""` removes the variable.
- *logo-text* needs a systemd-boot that knows it. One that doesn't ignores
  the line and shows the menu for `timeout` seconds instead, and so does a
  build that predates *logo-text* using `timeout`. `bootctl update` won't
  replace a loader with one of the same version, so if *$BOOT* has an older
  build than */usr*, `bootctl install` copies it over.
- `timeout = 0` boots after about 100 ms, too short to open the menu, with
  or without `logo_text`. Only use it if you never need the menu, or have
  another way in, like the `systemctl` command above.

# COMPOSE-TIME USE

`boot-manager update --offline` composes a bootable image instead of updating
the running system, and there *entry_token* and *cmdline* are **required**.

## Why no fallback?

Because the build host's */etc/machine-id* and */etc/kernel/cmdline* aren't
the image's. A silent fallback would bake the builder's identity and root
device into somebody else's image. An image builder knows both values, so it
has to say so.

## Does tier host work offline?

Yes. The compose pass reads the kernel's module tree out of its image for the
generator, and removes it when the pass ends. A *template* that names
`{sysroot}` then needs `update --sysroot`, since */* is the build host, not
the image. `boot-manager` refuses the pass without it.

Early microcode needs `--sysroot` offline too, on every tier, for the same
reason: the build host's microcode isn't the image's. Set
`microcode = "none"` if you really want an offline pass without one.

*boot_root* should point into the tree being composed too, just like `--usr`
and `--state`.

# EXAMPLES

An atomic system whose kernel needs no initrd. This is about the shortest
useful file:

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

*template* must be a single-line array. There's no line continuation.

An image being composed, where both identity values are spelled out:

```toml
boot_root   = "/boot"
entry_token = "0a1b2c3d4e5f60718293a4b5c6d7e8f9"
cmdline     = "root=PARTLABEL=root ro"
timeout     = 3
extra       = 0

[initrd]
tier = "none"
```

A system installed onto hardware whose storage driver is a module. It
generates a generic initrd with dracut, both at install time and on every
later update:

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
