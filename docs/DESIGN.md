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

## 4. Chosen model: kernels as first-class immutable slices

Each `(type, version)` kernel is its own signed erofs **kernel slice**, carrying
`vmlinuz`, `System.map`, config, and the entire `/lib/modules/<kver>` tree,
content-addressed in the same payload store as everything else. Then:

- Installing a kernel references a slice. Atomic. No live tree is mutated.
- The manager owns the *set of active references and boot entries*, not file
  mutation. Modules live immutably inside the slice; the manager alone decides
  which slices stay referenced. This is how "the boot manager owns
  `/lib/modules/<kver>`" is satisfied -- as custody, not as `rm -rf`.
- GC unreferences a slice; backing bytes are reclaimed when no reference
  remains. Whole-artifact, never an in-place edit.
- Retention (a)-(e) plus X becomes a pure reference-retention policy over kernel
  slices -- computed exactly like CBM's per-type keep-set, emitting keep/drop
  decisions instead of `unlink`.
- Kernels are decoupled from the `/usr` deployment, so multi-flavor
  boot-what-you-choose survives without combinatorial deployments.

Two things do not change from CBM and should not:

- The ESP still gets plain FAT `vmlinuz` + `initrd` copies and bootloader
  entries (firmware cannot read erofs). The manager sources them from the kernel
  slice. The ESP is the one mutable, non-slice surface.
- The running kernel loads modules from the read-only active slice, which is a
  mount, not a write.

## 5. Stores and ownership

| Store | Medium | Owner | Lifecycle |
|---|---|---|---|
| Kernel slice (`vmlinuz` + `/lib/modules/<kver>` + config + System.map) | signed erofs, content-addressed | boot-manager (references) | referenced on install, dropped on GC |
| ESP entries (`vmlinuz` + `initrd` + loader entry) | FAT ESP | boot-manager | mirrors the keep-set; rewritten only on change |
| Boot journal (success markers, running kver) | writable `/var` | boot-manager | append on `report-booted`, read on `update` |

Nothing the package manager does erases a kept kernel's modules, because the
package manager never owns the durable copy -- the slice does.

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

## 7. Hard constraints on kernel packages

- **Unique `uname -r` per type.** Each flavor bakes a distinct
  `CONFIG_LOCALVERSION` (`6.18.2-stable`, `6.18.2-lts`, `6.18.2-mainline-debug`).
  Module trees and boot entries are keyed by kver; a collision silently clobbers
  another flavor.
- **initramfs.** Either a generic initrd ships inside the kernel slice (CBM's
  default, simplest and most reproducible) or it is generated host-side at sync
  time. The manager copies/orders it onto the ESP, including early microcode
  (`*-ucode.cpio` first). Open question -- see section 9.
- **Install-time trigger.** A package post-transaction step calls
  `boot-manager update` so a freshly installed kernel (rule d) appears in the
  menu immediately, not at the next unrelated invocation.

## 8. ESP sizing

N kernels times (`vmlinuz` + initrd, the latter often tens of MB) on a FAT ESP
adds up. Either size the ESP for the maximum N up front, or split: keep
`vmlinuz`/initrd on an ext4 `/boot` (XBOOTLDR, BLS Type 1) and only the loader
stub on the ESP. Decide before X's upper bound is exposed in config.

## 9. Open questions

- initramfs ownership: generic-in-slice vs host-generated. Generic is
  reproducible and simple but larger and less tuned; host-generated is the
  inverse and reintroduces a non-deterministic step.
- ESP layout: single FAT ESP vs ESP + XBOOTLDR split, and the resulting cap on
  X.
- Slice mount strategy for `/lib/modules`: per-kernel mount vs a merged view
  across active kernel slices, and how the running deployment composes it.
- Bootloader backends: systemd-boot (UEFI) first; GRUB (BIOS legacy) parity
  later. BLS entries as the common output.
- Default-selection policy on a mixed-type system: follow running type's tip
  (current sketch) vs a global newest vs an explicit user pin.
- Reference/GC interaction with the host distribution's wider deployment GC, so
  the two reapers do not fight.

## 10. Relationship to the host distribution

This workspace is standalone but is shaped to drop into an atomic, slice-based
distribution:

- The kernel slice is the same immutable, signed, content-addressed erofs
  artifact that the distribution's composition layer already produces; the
  payload store is the same content-addressed store.
- compose-disk-style image building is just the manager's first `update` pass:
  same keep-set, same ESP write, run at build time instead of on a live system.

## 11. Module layout in this crate

- `policy` -- pure keep-set computation. The valuable, fully testable core.
- `kernel` -- kernel identity (`kver`, type, release, booted flag).
- `store` -- `SliceStore` seam: list/tips/reference/unreference kernel slices.
- `esp` -- `EspWriter` seam: ensure/remove/set-default ESP entries.
- `journal` -- `BootJournal` seam: running kver, success markers, report-booted.
- `manager` -- orchestration: wire the seams to the keep-set and run a pass.

The seams are traits so the mechanism can be backed by real slices, by the host
distribution's stores, or by in-memory fakes in tests, without touching policy.
