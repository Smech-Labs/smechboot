# boot-manager -- design

Kernel and boot-entry custody for atomic, slice-based Linux systems.

Status: design. Author: Auke Kok <sofar@foo-projects.org>.

## 1. Problem

Kernels must not be installed straight into `/boot` and erased on upgrade. A
running system has to retain several kernels at once and always keep a working
fallback. clr-boot-manager (CBM) solved this for Clear Linux, but its mechanism
assumes a mutable, file-granular `/usr` it can `rm -rf` into. That assumption is
incompatible with an atomic distribution whose `/usr` is a sealed, signed erofs
image. This component keeps CBM's *policy* and replaces its *mechanism*.

### 1.1 Retention requirements

For every kernel the user actually boots, the manager must always keep:

- (a) the currently running kernel;
- (b) the previously successfully booted kernel;
- (c) up to X more older kernels, X >= 0, chosen by the user in config;
- (d) a future kernel that arrived via update but has not been booted yet;
- (e) the current installed version of each `linux-kernel-*` package.

### 1.2 Multi-package complication

Kernels come from several source packages -- `linux-kernel-stable`,
`linux-kernel-lts-6.18`, `linux-kernel-mainline-debug`, and so on. We call each
family a *type*. Rules (a)-(e) are evaluated independently per type, and they
follow what the user *chooses to boot*, not merely what is installed.

Worked example: `linux-kernel-mainline-debug` is installed but never booted.
Only rule (e) applies to it, so exactly one copy ever appears in the boot menu.
The moment the user boots it, it enters boot history, and rules (a)-(c) begin
retaining its older versions across updates -- "regardless of what is installed",
because the retained copies live in the manager's stores, not in the package DB.

### 1.3 Modules are not optional

Everything stated for kernels applies to their modules. A retained or running
kernel whose `/lib/modules/<kver>` has been removed is bootable but broken: the
first late-loaded module (hotplug, a filesystem mounted later) fails. The
initramfs hides this for early boot only. Module durability is therefore a hard
requirement, co-equal with kernel-image durability.

## 2. Why CBM's mechanism does not fit

CBM keeps kernel sources at `/usr/lib/kernel/<namespace>.<type>.<ver>` and
`/usr/lib/modules/<kver>`, parallel-installed and marked "resident/permanent" so
package upgrades never reclaim old versions. CBM itself is the sole reaper:
`remove_kernel` unlinks the ESP copy and `rm -rf`s `/usr/lib/modules/<kver>`.

This rests on two operations an atomic `/usr` forbids:

1. Growing `/usr` over time -- a sealed, signed erofs cannot be appended to.
2. `rm -rf` inside `/usr` -- a mounted, signed erofs cannot be edited.

Resident/permanent marking is also an rpm/swupd per-file concept; a slice model
owns paths at slice granularity, with each path owned by exactly one slice.
Clear gets away with CBM because swupd's `/usr` is a normal mutable tree: Clear
is stateless, not image-atomic. CBM has no answer for a sealed-image world.

## 3. The design fork

Two native shapes exist, each missing a property we want:

- Atomic-native (ostree/bootc): one kernel sealed inside each `/usr` deployment.
  "Keep N kernels" becomes "keep N deployments". Beautifully immutable, but a
  deployment has exactly one kernel, so it cannot express requirement 1.2
  (several flavors installed at once, chosen at the boot menu within one
  userspace).
- CBM-native: many kernels, one userspace, boot-time choice -- but needs the
  mutable `/usr` we have sealed.

We want CBM's selectability with atomic immutability. Neither off-the-shelf
model delivers both.

## 4. Chosen model: `/usr` is a read-only source; boot-manager owns a cache

`/usr` -- whether populated by RPM packages (FHS) or by a signed erofs `/usr`
slice (atomic) -- is a read-only **source** whose lifetime belongs to the
package/slice upgrade mechanism, not to boot-manager. An upgrade reaps `/usr`,
taking the old kernel's `vmlinuz` and `/lib/modules/<kver>` with it. boot-manager
therefore cannot anchor durability to `/usr` in either composition, must never
write or delete under `/usr`, and never calls the package manager.

Instead, boot-manager copies the kernels it keeps OUT of `/usr` into its own
durable **cache** under `/var/lib/boot-manager`, reaps THAT cache per the
keep-set, and serves both the ESP and runtime `/lib/modules/<kver>` from it. The
cache -- not `/usr` -- is the single system of record, identical for FHS and
atomic. Each kernel is delivered as a single signed **erofs image**
(`/usr/lib/kernels/<kver>.erofs`, carrying vmlinuz + the depmod'd
`/lib/modules/<kver>` + config + System.map), with an optional sibling
`<kver>.devel.erofs` build tree -- the full layout is the kernel package contract,
`docs/KERNEL-PACKAGE-CONTRACT.md`. Then:

- Keeping a kernel imports its image into the cache. Idempotent: a unique kver
  pins the bytes, so a re-import is a no-op. One streaming file (not an exploded
  tree) is what makes the copy cheap; on a same-filesystem XFS/btrfs the import
  hardlinks/reflinks, otherwise (other filesystems, atomic's read-only erofs
  `/usr`, cross-filesystem) it byte-copies the single image.
- The manager owns the *cache contents and boot entries*. GC evicts from the
  cache, never from `/usr`. This is how "the boot manager owns
  `/lib/modules/<kver>`" is satisfied -- as custody of a copy, not as `rm -rf` of
  the source.
- Retention (a)-(e) plus X is computed over the union of cached kernels and the
  kernels currently in `/usr`, exactly like CBM's per-type keep-set, emitting
  keep/evict decisions. A kept kernel whose `/usr` source has since been reaped
  survives because the cache still holds it.
- The boot menu is a **promise of full bootability**, not an offer: every kept
  kernel is *materialized* (modules resident), not just the running one. There is
  no lazy/just-in-time extraction that could fail at boot. (Modules are not
  optional -- section 1.3.)
- Kernels are decoupled from the `/usr` deployment, so multi-flavor
  boot-what-you-choose survives without combinatorial deployments.

This rejects CBM's model, where the only copy lives in `/usr` and is `rm -rf`d
there. Two consequences follow:

- The ESP still gets plain FAT `vmlinuz` + `initrd` copies and bootloader entries
  (firmware cannot read erofs). The manager reads `vmlinuz` out of the cached
  image, not from `/usr`. The ESP is the one mutable surface besides the cache.
- Materializing a kernel mounts its cached erofs read-only and assembles
  `/lib/modules/<kver>` as an **overlay**: the signed image as the lower layer,
  plus a writable per-kernel upper in the cache. Base modules stay signed and
  immutable; out-of-tree/DKMS modules build into the writable upper and `depmod`
  copies up. Late and hotplug loads work, custom modules work, and both survive
  `/usr` being reaped. No decompress-to-disk and no second copy of the base set.
- **Where the cache is itself on overlayfs, the upper goes on a tmpfs.** A live
  system's `/` -- and so `/var` -- is an overlay, and overlayfs refuses an
  upperdir on another overlay (`filesystem on .../upper not supported as
  upperdir`), which left such a system with an empty `/lib/modules/<kver>`.
  So `materialize` checks the filesystem under `<kver>/`, and on overlayfs
  mounts a tmpfs at `<kver>/volatile/` and takes `upper/` and `work/` from it.
  Locally built modules then last until reboot, which is what everything else
  on a live medium's overlay does; an installed system keeps its on-disk upper.

## 5. Stores and ownership

| Store | Medium | Owner | Lifecycle |
|---|---|---|---|
| Kernel source (`<kver>.erofs` image + `.meta`, optional `.devel.erofs`) | `/usr/lib/kernels` -- RPM files (FHS) or signed erofs `/usr` slice (atomic) | package/slice upgrade mechanism | appears on install, reaped on upgrade -- read-only to boot-manager |
| Kernel cache (copied-out `<kver>.erofs` + writable module overlay upper) | writable `/var/lib/boot-manager` | boot-manager | imported + materialized when kept, evicted on GC |
| ESP entries (`vmlinuz` + `initrd` + BLS Type 1 entry + `loader.conf`) | FAT ESP (or ext4 `/boot` on split) | boot-manager | mirrors the keep-set; rewritten only on change |
| Initrd cache (host-gen path) | writable `/var`, keyed by inputs-hash | boot-manager | regenerated on cache miss during `update`, or for every kept kernel on `update --regenerate-initrd`; derived from the cached `/lib/modules/<kver>` |
| Boot journal (success markers, running kver) | writable `/var` | boot-manager | append on `report-booted`, read on `update` |

Nothing the package manager or a slice upgrade does erases a kept kernel's
modules, because the durable copy lives in boot-manager's cache, never in `/usr`.

## 6. Keep-set algorithm

Implemented as a pure function (`policy::compute_keep_set`). KEEP is the union,
per type, of:

- per-package-current (covers d + e): the current vendor selection ("tip") of
  each type, taken from a `default-<type>` reference, never from version
  comparison;
- boot-history (covers a + b + c): the running kernel; the last successfully
  booted kernel (highest release with a success marker); and the X next
  most-recent successfully booted kernels.

Everything else is reaped. The running and tip kernels are kept even if never
booted. CBM keeps exactly running + tip + last-good per type; the X-extra knob
(rule c) is the one feature added on top.

### 6.1 Safety: GC only when running is known

If the running kernel cannot be determined, the manager ensures the keep-set on
the ESP but performs no reaping at all (`UpdateReport::gc_skipped`). This matches
CBM and prevents a half-identified system from deleting its own fallback.

### 6.2 Boot success gates demotion

A kernel becomes "last good" only after a success marker is written, and the
marker is written only after a boot-assessment signal fires (e.g. systemd
`boot-complete.target`), via `report-booted`. GC runs after that. So booting a
new tip for the first time cannot evict the prior known-good until the new one
has proven itself.

### 6.3 Default selection

systemd-boot is the UEFI bootloader. Each kept kernel is a BLS Type 1 entry.
The saved default is the `LoaderEntryDefault` EFI variable: `bootctl
set-default` writes it, and so does a user pressing `d` on an entry at the
menu. Once set it overrides `loader.conf`'s `default @saved`, which only names
the last-booted entry (`LoaderEntryLastBooted`) for a machine that has no saved
default. boot-manager owns the `default`, `timeout` and `logo-text` lines of
`loader.conf`; every other line (`editor no`, `console-mode`, ...) is the
administrator's and is carried over untouched when it rewrites the file.

`timeout 2` and `logo-text yes` are written by default. With logo-text the
loader keeps the menu hidden, draws the booting entry's title under the
firmware logo and waits `timeout` seconds for Esc instead of counting the menu
down; `timeout 0` draws the title and boots after the 100 ms firmware input
needs, which no one can hit. One key sets the wait for both shapes, so there
is no second timeout to discover. With `logo-text no` the menu is shown for
`timeout` seconds as stock systemd-boot does. A loader that does not know the
key ignores it with a warning and shows the menu for `timeout` seconds. Owning
the line, rather than leaving it to the administrator, is what makes the
default safe: every install boots straight to the firmware logo with no
config, and Esc still opens the menu.

Menu order comes from two fields, not one. The entry's `sort-key` is the kernel
*type*, which groups the flavors and is what keeps them out of the filename
order systemd-boot falls back to when no sort key is set. Within a type every
entry carries the same key, so the order there is systemd-boot's own descending
`version` compare -- and `version` is the kver. That is newest-first, and it
agrees with the `release` ordering policy uses for boot history (section 6)
because both are functions of the same version and package release. The two can
only diverge if `release` stops being derived from the version, and then the
menu would show one order while the reap followed another; see the kernel
package contract, section 3.

The entry `title` is what the menu, and a loader that draws the booting
entry's name on screen, shows: `<name> <kver>`. The name is the target's
os-release `VERSION_CODENAME`, first letter raised ("Bookworm 6.18.2-stable"),
read from `<root>/usr/lib/os-release` beside the kernels directory, so an
offline pass reads the image's file and never the build host's. Without the
field the name is the kernel type, as before. The title takes no part in
ordering.

Two writers share that one variable: the user's `d` at the menu, and
boot-manager's own seed. The value alone cannot say which wrote it, so the
manager records the kver it last seeded, on durable state at
`/var/lib/boot-manager/default-seeded`. That record is the tie-breaker:

- **saved == our record** -- still ours, so it follows the running type's
  *proven pick* (below). Without this an upgraded machine silently reverts to
  the kernel it was first seeded with, on every reboot, forever.
- **saved != our record** -- a human moved it. Left alone until the entry it
  names is reaped, at which point the repair below applies.
- **no record** -- read as ours. Every such value was seeded by boot-manager,
  which until the record existed was the only writer in the ordinary flow; the
  alternative is leaving every existing install frozen. A deliberate pick made
  before the record survives one pass, and re-pinning it makes it stick.
- **saved names an entry outside our token** -- another OS, another
  installation, set by a human or another tool. Never ours, whatever the
  record says, and left alone for good: whether that entry still exists is
  not something boot-manager can see.
- **saved is unset, or names a reaped entry** -- seed/repair to the proven
  pick.

The proven pick is the running type's tip once it has booted successfully, and
until then the newest kernel of that type that has (the keep-set's last-good).
Only when no kernel of the type has ever booted does it fall back to the
unproven tip, since there is nothing better to name. The saved default never
advances onto a kernel that has yet to boot.

That rule is not optional. systemd-boot looks the saved default up without
consulting the boot counter, so an entry that has spent every try -- `+0-3` --
is still the default and is booted again on every start; a bad entry is only
sorted to the end of the menu. A default on an unproven kernel that panics
loops the machine until someone at the console picks another entry, which on a
locked-root image means the hypervisor console.

A new tip still gets tried without anyone at the menu. When the tip of the
running type has not booted and the saved default is ours but names another
kernel, `update` sets the tip as the loader's one-shot entry
(`LoaderEntryOneShot`, via `bootctl set-oneshot`). systemd-boot boots it once
and clears the variable; if it fails, the next start comes back to the saved
default by itself. If it comes up, `report-booted` marks it good and then
re-runs this default selection, which now advances the saved default onto it.
That is why `report-booted` touches the default at all: `update` runs only when
a kernel is installed, so without it the next reboot would return to the old
kernel until some later install.

The one-shot is armed only by `update`, never at boot, so a failed tip is tried
once per `update` pass rather than on every start. Where boot counting is on,
a tip whose counter is spent (`+0-<n>`) is not armed again, which bounds even
repeated manual `update` runs. A user's own pin suppresses the trial: a default
that is not ours says which kernel to boot, and a one-shot would override it.

## 7. Hard constraints on kernel packages

- **Unique `uname -r` per type.** Each flavor bakes a distinct
  `CONFIG_LOCALVERSION` (`6.18.2-stable`, `6.18.2-lts`, `6.18.2-mainline-debug`).
  Module trees and boot entries are keyed by kver; a collision silently clobbers
  another flavor.
- **initramfs.** Whether a kernel needs an initrd -- and who builds it -- is a
  seam (`InitrdProvider`), because boot-manager serves several composition
  consumers (section 10) with different answers. Three tiers, chosen per
  `update` from config:
  - *none* -- built-in storage + fs drivers reach root directly; the entry
    carries no `initrd` line. The simple/FHS-minimal case and the fast path.
  - *host* -- generated on the system by reading the cached
    `/lib/modules/<kver>` (so generation survives `/usr` being reaped), via a
    config command template. dracut, mkinitcpio, or any tool drops in;
    boot-manager stays engine-agnostic. For the traditional FHS/RPM world.
  - *prebuilt* -- produced at compose time and placed, not generated. This is
    the atomic/slice consumer: urlinux resolved the signed slice root (erofs
    `/usr` read-only + overlay for `/etc`,`/var`) to be assembled by
    **systemd-in-initrd fused into a UKI** (kernel + initrd + cmdline), built by
    compose-disk; dm-verity is deferred and, when it lands, handled by
    `systemd-veritysetup` in that same initrd (urlinux PATH-TO-BOOTABLE-VM
    Q4/Q5, B4). A UKI is one signed `EFI/Linux/*.efi` (BLS Type 2) with no
    separate initrd file, so this tier is really a UKI-aware `EspWriter` mode,
    not an `InitrdProvider` output -- the seam change is tracked in section 9. A
    bespoke *thin* Rust initrd was considered and rejected: it duplicates
    systemd-in-initrd against the resolved design (no dracut/busybox/Python
    early userspace).

  boot-manager owns host generation -- the single entrance point, invoked by the
  install-time `boot-manager update` trigger, never a per-package generator
  step. Host-generated initrds are cached in writable `/var`, keyed by a hash of
  the kver and the command template (which stands in for engine and config),
  plus -- only when there is one -- a content hash of the kernel's overlay upper
  (`KernelCache::local_modules`), so a DKMS install or rebuild for a kept kernel
  regenerates that kernel's initrd on the next pass. The kver already pins the
  shipped modules, so only the local layer needs hashing, and leaving it out
  when it is empty keeps every DKMS-free key what it was. This does rebuild a
  proven fallback's initrd unasked, which is deliberate: DKMS has already
  changed that kernel's module tree, and an initrd that still carries the old
  in-tree driver loads it first and shadows the DKMS one. A failed rebuild fails
  the pass before the ESP is touched, so the fallback keeps booting its old
  copy. `update` regenerates only on a cache miss and the ESP write stays a cheap
  byte-copy off the boot-critical path. The ESP keeps that key beside its copy
  (`$BOOT/<token>/<kver>/initrd.key`) and recopies when it changes, so a new
  template reaches kernels already on the menu. The key does not see the
  generator's own tooling or config, so an upgraded dracut or an edited
  `/etc/dracut.conf.d` takes effect only through `update --regenerate-initrd`,
  which rebuilds past the cache, replaces the cached image only once the build
  succeeds, and marks the result fresh: the ESP recopies a fresh initrd under
  an unchanged key, and the microcode layer rebuilds its combined image over a
  fresh tier image. Detecting such changes on its own -- config-named input
  paths folded into the key -- is a possible later step; rebuilding a proven
  fallback's initrd unasked would then be a policy question, since a broken
  generator would take out the fallback with the tip. An initrd is a
  *derived* artifact: its durability follows module durability (section 1.3),
  so it needs no store of its own beyond the `/var` cache and the ESP copy. Early microcode is a layer over every tier,
  not a template flag: boot-manager builds one uncompressed cpio from
  `{sysroot}/usr/lib/firmware/{intel,amd}-ucode` and prepends it to what the
  tier resolves -- for tier *none* it is the whole initrd, and the kernel,
  finding no `/init`, mounts root itself. The combined image is cached under
  `initrds/<kver>/ucode/`, keyed by the tier's key and the microcode bytes, so a
  microcode package update changes the key and recopies every kept entry.
  `EspWriter` only places bytes.
- **Install-time trigger.** A package post-transaction step calls
  `boot-manager update` so a freshly installed kernel (rule d) appears in the
  menu immediately, not at the next unrelated invocation.

## 8. ESP and cache sizing

N kernels times (`vmlinuz` + initrd, the latter often tens of MB) on a FAT ESP
adds up, and initrd size varies widely by provider: host-tuned initrds are
small, generic prebuilt ones large, a per-target matrix ships only the matching
(tuned-size) cell. The range is too wide to fix once, so layout is per-consumer
config, not a global constant: either a single FAT ESP sized for the maximum N,
or an ESP + ext4 `/boot` split (XBOOTLDR, BLS Type 1) with only the loader stub
on FAT for headroom. The split adds no new ownership surface -- `/boot` is a
keep-set mirror with the same lifecycle as the ESP entries (section 5), the
durable copy still living in the `/var` cache. The chosen layout caps X; expose
X's upper bound accordingly, per consumer.

A full ESP must not wedge `update`. Two rules keep it from doing so:

- Reaped entries leave the ESP before any kept kernel is copied, so a new tip
  gets the room the reap frees. (Copy-then-reap once ran out of room on the
  tip's initrd, failed the pass before its reap, and failed every pass after.)
- Each kernel's copies are measured against free space (`statvfs`, plus 1 MiB
  for FAT cluster rounding) before a byte lands, so a kernel that cannot fit
  leaves nothing half-written. On `EspFull`, `update` gives up kernels kept
  only by X, oldest release first (`policy::squeeze`), and retries; they are
  evicted like a reap and reported as `squeezed`. X is therefore a ceiling, not
  a promise. The mandatory set (running, tip, last-good) is never given up --
  an ESP that cannot hold it fails the pass -- and nothing is squeezed while
  the running kernel is unknown (section 6.1).

The `/var` cache holds N per-kernel erofs images (each carrying a full
`/lib/modules/<kver>`), so it dwarfs the ESP and must live on roomy writable
storage, never on FAT. Because each kernel is one image mounted read-only (not an
extracted tree), residency for every kept kernel costs only the image plus a
small writable overlay upper, not a second copy of the base modules. On a
same-filesystem XFS/btrfs the import is a hardlink/reflink, so cache cost is near
zero until the source is reaped; on other filesystems (and atomic) it is a single
streaming copy and N bounds real disk use. Either way the same X cap applies.

A kernel whose `devel.erofs` is installed adds that image to its cache entry:
about 64 MiB for a 7.2 stable kernel, against roughly 80 MiB for the kernel image
itself. It is cached only where a kernel's dev package is installed, so a
machine that never builds modules pays nothing, and one that does pays it per
kept kernel, under the same X cap.

## 9. Open questions

- initrd / root assembly: RESOLVED (2026-07-08). The atomic slice consumer
  assembles the signed root with systemd-in-initrd shipped as a UKI, built at
  compose time; dm-verity deferred (urlinux PATH-TO-BOOTABLE-VM Q4/Q5). A
  bespoke thin initrd is rejected. Host-gen (FHS) is a pluggable command
  template, engine-agnostic (section 7). Still open, and now the real next
  mechanism: a UKI-aware `EspWriter` mode (Type 2 `EFI/Linux/*.efi`, no split
  initrd line), and the compose-disk / boot-manager ownership boundary for
  per-kernel UKI placement -- compose-disk builds the first image (its B4), and
  boot-manager should own every subsequent add/reap and rollback, but no repo
  draws that hand-off yet.
- default ESP layout per consumer: which of single-FAT vs XBOOTLDR-split is the
  default for each composition consumer, and the resulting cap on X (section 8).
- Bootloader backends: systemd-boot (UEFI) is settled (section 6.3); GRUB (BIOS
  legacy) parity later. BLS Type 1 entries are the common output, so the GRUB
  backend reuses them.
- FHS reaper coordination: on a stock RPM system dnf already reaps kernels via
  `installonly_limit`, so boot-manager's keep-set and dnf's limit are two reapers
  over the same set. They must not fight (section 10).
- ~~Runtime mount plumbing for `/lib/modules/<kver>`~~ **settled.** `update`'s
  materialization is a set of mounts, and a reboot drops them: without
  something to re-establish them, `/lib/modules/<kver>` on a fresh boot is
  empty and every `modprobe`, udev `MODALIAS` hotplug and in-kernel
  `request_module` fails. `boot-manager mount-modules`, from
  `boot-manager-modules.service`, materializes the *running* kernel alone from
  the cache and binds the merged tree onto `/lib/modules/<kver>`, once per
  boot, after the mount carrying the state directory and before udev coldplug
  and modules-load. The rest of the keep-set stays `update`'s business.

  **Amended 2026-10-28: out-of-tree builds for the rest of the keep-set.** A
  module builder needs `/lib/modules/<kver>` -- and its `build/` tree -- for
  every kept kernel, not only the running one: the kernel just installed is the
  one a rebuild matters for. That is still not boot-manager's to serve. Binding
  every kept kernel host-wide would put mounts nobody asked for under udev and
  modprobe on every boot, and the build tree (`devel.erofs`, contract 4.3) is
  needed only while something compiles. So the consumer assembles its own view:
  the distribution's dkms re-runs itself in a private mount namespace, binds
  each materialized kernel's `<kver>/modules` overlay at `/lib/modules/<kver>`
  and loop-mounts its cached `devel.erofs` at `build/`, and everything goes when
  it exits. Modules it installs land in the same overlay upper a host-wide
  bind would show, so they load once that kernel boots. boot-manager's part is
  only to cache `devel.erofs` with its kernel -- on first import, or on a later
  `update` if the image arrives after its kernel -- and to reap it with that
  kernel.
- ~~Compose-time materialization~~ **settled 2026-08-03.** At a build-time
  `update` (running kernel absent) loop-mounting is unavailable -- an image
  builder composes unprivileged, and neither loop devices nor erofs are mountable
  from a user namespace -- so `ExtractMounter` reads `vmlinuz` out of the image
  with `fsck.erofs --extract`. It sits behind the `Mounter` seam rather than
  `KernelCache`, which turned out to be the narrower cut: the cache's copy-out,
  layout and metadata are already unprivileged, and only the two mount calls
  needed replacing. `boot-manager update --offline` selects it, together with
  `RunningSource::Absent`; `--usr` points discovery at the tree being composed.

  It materializes *less* than a mount: `vmlinuz` only, and no module overlay.
  Unpacking the depmod'd module tree would duplicate -- uncompressed -- the
  `image.erofs` imported beside it, and there is no running kernel to serve
  modules to; `mount-modules` establishes the real tree on the first boot. So a
  compose-time `update` promises a bootable *menu*, and the cache completes
  itself when the system first runs. Cost of the split: the extracted `vmlinuz`
  (~16 MiB) stays in the cache dir, shadowed by the erofs mount from first boot
  onward, in exchange for making a repeated compose pass a no-op.

  **Amended 2026-09-24: offline host tier.** An install onto hardware whose
  storage driver is a module (an sdhci eMMC controller, first seen) needs an
  initrd from the install pass itself, and the original refusal of any
  module-reading tier offline left no way to get one. So with the *host* tier
  `MounterBackend::offline` runs `ExtractMounter::with_modules`: the overlay
  step reads `lib/modules/<kver>` out of the image into the overlay's mount
  point, where the generator's `{modules_dir}` points, and the backend removes
  it on drop -- the extraction stands in for a mount, so it goes away like
  one rather than sitting uncompressed in the image and under the first
  boot's real overlay. With modules, `is_mounted` answers only for this run,
  so every pass re-extracts. The template gains `{sysroot}` (`--sysroot`,
  default `/`) so the generator builds from the target's tooling and config,
  and offline a template naming it requires the flag, the same rule as
  entry_token and cmdline. The initrd cache key is taken before
  substitution, so the installed system's first live pass reuses the initrd
  its installer built.

  `{modules_dir}` is `KernelCache::kmoddir`, not the overlay mount point:
  dracut-ng refuses a `--kmoddir` that does not end in `lib/modules/<kver>`,
  and dracut-install places each module in the initrd at the part of its
  source path from the first `/lib/modules/` on, as a string. So the cache
  keeps `<kver>/tree/lib/modules/<kver>` as a relative symlink to
  `../../../modules`. A symlink rather than moving the mount point, which
  would strand the overlays and binds of every running system on upgrade.

  Offline never sets a saved default -- the manager only touches it when a
  running kernel is known -- so `loader.conf` keeps `default @saved` and
  systemd-boot falls through to its own ordering. With a single seeded entry
  that is unambiguous.
- ~~A kept image the running kernel cannot mount~~ **settled 2026-09-12.** The
  residency promise assumes the running kernel can read every kept image, and
  a compressor change breaks that: a zstd kernel image arriving on a host whose
  running kernel lacks `EROFS_FS_ZIP_ZSTD` refuses to loop-mount, the pass
  aborts, and the new kernel never reaches the menu -- stranding the host on
  the one kernel that can never read it. A live `update` therefore runs
  `FallbackMounter`: a refused mount reads `vmlinuz` out with `fsck.erofs`, the
  same extraction the compose-time pass uses, and stacks no overlay. The entry
  is bootable and `mount-modules` mounts the image once that kernel runs.
  `is_mounted` stays the primary's answer, so each later pass retries the real
  mount. The fallback is not taken with an initrd tier that reads modules,
  which would build an initrd from the empty tree; that case fails as before.

## 10. Relationship to the host distribution

boot-manager is one shared mechanism for a distribution composed in more than
one way -- FHS (the lowest common denominator, package-based, like normal RPM),
slice-based / atomic, and potentially others to follow. The `policy` core is
identical for all of them; only the mechanism behind the seams (`KernelSource`,
`KernelCache`, `EspWriter`, `BootJournal`, `InitrdProvider`) varies per consumer.
Nothing in policy is atomic-specific. The copy-out-to-cache model (section 4) is
what makes one mechanism serve every consumer: in all of them `/usr` is the
read-only source and boot-manager's `/var` cache is the durable store. Only the
`KernelSource` backend differs -- FHS scans `/usr/lib/modules` + `/usr/lib/kernel`,
atomic enumerates the active deployment's kernel slices.

- The atomic source is the same immutable, signed, content-addressed erofs `/usr`
  the composition layer already produces; on a same-fs XFS/btrfs the `KernelCache`
  import reflinks from it, so "copy out" is near-free until `/usr` is reaped.
- compose-disk-style image building is just the manager's first `update` pass:
  same keep-set, same import + ESP write, run at build time instead of on a live
  system.

**FHS reaper coordination.** On a stock RPM system dnf already reaps kernels via
`installonly_limit`, so without coordination dnf and boot-manager are two reapers
over the same kernels. The intended resolution: boot-manager owns retention (its
per-type keep-set is richer than dnf's flat count), but never deletes behind the
package DB -- it reaps only its own cache, and `/usr` kernel removal stays dnf's
job. dnf's `installonly_limit` is configured high enough not to evict a kernel
boot-manager still wants in `/usr` before it has been imported. boot-manager never
calls the package manager (section 4). Settling the exact `installonly_limit`
relationship is tracked in section 9.

## 11. Module layout in this crate

- `policy` -- pure keep-set computation. The valuable, fully testable core.
- `kernel` -- kernel identity (`kver`, type, release, booted flag).
- `store` -- two seams: `KernelSource` (read-only `/usr/lib/kernels` discovery:
  list/tips/artifacts) and `KernelCache` (boot-manager's durable `/var` store:
  import the erofs image, materialize it as an erofs+overlay mount, evict, plus
  cached `vmlinuz`/`modules` paths). `/usr` is never mutated. Package side: see
  `docs/KERNEL-PACKAGE-CONTRACT.md`.
- `esp` -- `EspWriter` seam: ensure/remove/set-default ESP entries. A pure byte
  placer -- `vmlinuz` is handed in as a cache path, the initrd as an optional
  resolved artifact (omitted for the no-initrd tier).
- `initrd` -- `InitrdProvider` seam: resolve a ready-to-place initrd, or `None`
  for the no-initrd tier. `InitrdBackend` dispatches the config-chosen tier
  (none / host / thin); thin is a loud-error placeholder -- the atomic consumer
  uses a prebuilt UKI instead (section 7), not a bespoke initrd.
- `host_initrd` -- concrete host tier: run a config command template
  (dracut/mkinitcpio/any tool) to build into a `/var` inputs-hash cache.
- `config` -- `/etc/boot-manager.toml` parser driving `update`.
- `journal` -- `BootJournal` seam: running kver, success markers, report-booted.
- `var_journal` -- concrete `BootJournal`: success markers as files under
  `/var/lib/boot-manager/booted/`, running kver from
  `/proc/sys/kernel/osrelease` (or `Absent` at build time). Driven by the
  `boot-manager report-booted` CLI from a post-`boot-complete.target` unit
  (`systemd/boot-manager-report-booted.service`).
- `systemd_boot` -- concrete `EspWriter`: rolls BLS Type 1 entries +
  `loader.conf` onto `$BOOT`, copies `vmlinuz`/`initrd` from the cache, and
  reads/writes the saved default and sets the one-shot entry behind an
  `EntryDefault` seam (efivarfs + `bootctl` for real, in-memory for tests).
- `manager` -- orchestration: union cached + `/usr` kernels, compute the
  keep-set, import + materialize kept kernels in the cache, write the ESP, then
  evict reaped kernels from the cache.

The seams are traits so the mechanism can be backed by a real `/usr` source +
`/var` cache, by the host distribution's stores, or by in-memory fakes in tests,
without touching policy.
