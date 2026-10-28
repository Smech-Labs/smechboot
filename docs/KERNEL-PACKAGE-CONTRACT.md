# boot-manager -- kernel package contract

Status: draft. Author: Auke Kok <sofar@foo-projects.org>.

This is the normative contract between a kernel **package** (or compose step) and
boot-manager. It applies identically to every composition consumer -- FHS
(package-based, like RPM) and slice-based / atomic -- because boot-manager treats
`/usr` as a read-only source in all of them (see `DESIGN.md` sections 4, 10). A
package that violates this contract is broken regardless of whether it "works"
on a given system today; the urlinux kernel package installing into `/boot` is
exactly such a violation.

## 1. The cardinal rule

A kernel package delivers its assets to `/usr` and nowhere else. It MUST NOT
write to, or expect anything from:

- `/boot` or `/boot/efi` -- owned exclusively by boot-manager (the ESP/XBOOTLDR
  mirror of the keep-set);
- `/var/lib/boot-manager` -- boot-manager's durable cache;
- the EFI boot variables / bootloader configuration.

A kernel installed straight into `/boot` is invisible to boot-manager's source
discovery, outside its custody, and erased on the next upgrade. That is the
precise failure this whole component exists to prevent (`DESIGN.md` section 1).

The package MUST NOT run `depmod`, generate an initramfs, run `kernel-install`,
or touch the bootloader at install time. Those are boot-manager's job, or are
baked at build time (section 4). The package's only post-transaction action is to
invoke the trigger in section 6.

## 2. Asset layout

All kernel assets live under `/usr/lib/kernels/`, one set per kernel, keyed by
its `<kver>` (the kernel's own `uname -r`):

```text
/usr/lib/kernels/<kver>.erofs          REQUIRED  signed image: vmlinuz + modules + config + System.map
/usr/lib/kernels/<kver>.erofs.sig      OPTIONAL  detached signature for the image (section 5)
/usr/lib/kernels/<kver>.meta           REQUIRED  discovery metadata (TOML; section 3)
/usr/lib/kernels/<kver>.devel.erofs    OPTIONAL  build tree for out-of-tree modules (section 4.3)
/usr/lib/kernels/default-<type>        REQUIRED  symlink -> <kver>.erofs : the per-type tip (section 3)
```

No other layout is recognized. There is no `/usr/lib/kernel/` (CBM's path), no
`/boot/vmlinuz-*`, no loose `/usr/lib/modules/<kver>` tree. The single per-kernel
erofs image is the unit of delivery, caching, and reaping.

### 2.1 Why a single erofs image per kernel

boot-manager copies kept kernels out of `/usr` into its own cache, because `/usr`
is reaped by upgrades (`DESIGN.md` section 4). A single image makes that copy one
streaming file instead of thousands of small `.ko` files -- decisive for the
atomic and cross-filesystem cases, which cannot hardlink/reflink and must copy in
full. At runtime the image is mounted read-only, so a kept kernel's modules are
served live from the signed image with no decompress-to-disk and no second copy.

## 3. Discovery metadata (`<kver>.meta`)

boot-manager must compute the per-type keep-set without mounting every image, so
each kernel ships a small plain TOML sidecar:

```toml
type    = "stable"     # the kernel type / source-package family
release = 20260618      # monotonic ordering within the type; higher is newer
```

- `type` -- the family used for per-type retention (`stable`, `lts-6.18`,
  `mainline-debug`, ...). Retention rules are evaluated independently per type
  (`DESIGN.md` section 1.2).
- `release` -- a monotonically increasing integer **within a type**; higher is
  newer. boot-manager orders history by this, never by parsing version strings.
  It is never compared across types.

`<kver>` itself comes from the filename, so it is not repeated in the file. The
`.meta` carries policy metadata only; it is not security-critical (a wrong value
mis-orders retention, it does not break trust -- the payload is the signed image).

The current vendor selection ("tip") of each type is the `default-<type>`
symlink, NOT the highest `release`. This lets the vendor pin a tip that is not the
newest build, and matches `DESIGN.md` section 6.

## 4. Image contents

### 4.1 `<kver>.erofs` (required)

A signed erofs image whose root contains exactly the durable kernel payload:

```text
/vmlinuz                       the kernel image (Secure Boot-signed as usual)
/lib/modules/<kver>/           the complete in-tree module set, INCLUDING the
                               depmod output (modules.dep, modules.alias,
                               modules.symbols, *.bin), generated at build time
/config                        the kernel build config
/System.map                    the symbol map
```

`/lib/modules/<kver>` MUST be complete and depmod'd at build time: boot-manager
never runs `depmod` for the base set. Module files may themselves be compressed
(`*.ko.zst`); the erofs wrapper is about single-file delivery and read-only
mounting, not re-compressing already-compressed modules.

The initramfs is deliberately NOT part of this image. boot-manager owns the
initrd via the `InitrdProvider` seam (`DESIGN.md` section 7); a consumer that
ships prebuilt initrds delivers them through that seam, not inside the kernel
asset.

### 4.2 Unique `uname -r` per type (hard requirement)

Every flavor MUST bake a distinct `CONFIG_LOCALVERSION` so its `<kver>` is unique
across all types (`6.18.2-stable`, `6.18.2-lts-6.18`, `6.18.2-mainline-debug`).
The `<kver>` is the key for the image filename, the module tree, the cache entry,
and the boot entry. A collision silently clobbers another flavor's modules and
boot entry. This is non-negotiable.

### 4.3 `<kver>.devel.erofs` (optional)

The kernel build tree, for compiling out-of-tree modules (DKMS, akmods, custom
drivers). When present, boot-manager copies it into its cache beside the
kernel's image -- on first import, or on a later `update` if the image arrived
after its kernel -- and reaps it with that kernel. Its root is the build tree
DKMS expects:

```text
/                              headers, Makefile, Module.symvers, scripts/, .config, ...
```

It is a separate sibling image, not bundled, because the build tree has a
different lifecycle from the boot-critical payload: it is needed only on systems
that build modules against a given kernel, and is often larger than the kernel
itself. boot-manager does not mount it: it is not part of the boot promise,
and only the builder knows when it needs it. The consumer mounts it read-only
at `/lib/modules/<kver>/build` for the duration of a build; the distribution's
dkms does that in a private mount namespace, preferring the cached copy, and
also binds each kept kernel's overlay at `/lib/modules/<kver>` there, since
boot-manager serves only the running kernel's at that path. A kernel image
should ship `lib/modules/<kver>/build` as an empty directory, so that mount
point writes nothing to the overlay's upper.

Custom-built modules are fully supported and persistent: boot-manager assembles
`/lib/modules/<kver>` as an overlay of the read-only signed image (lower) and a
writable per-kernel upper in its cache. DKMS installs into the upper and reruns
`depmod`; base modules stay signed and immutable, locally-built modules live in
the writable layer. Locally-built modules still require local (MOK) signing under
Secure Boot, exactly as today -- boot-manager provides the writable layer, it
does not change module-signing policy.

## 5. Verification

Moving an image out of `/usr` drops the integrity umbrella the source provided
(the signed `/usr` erofs for atomic, the package DB for FHS). Each `<kver>.erofs`
(and `<kver>.devel.erofs`) SHOULD therefore be independently verifiable -- a
detached `<kver>.erofs.sig`, an embedded signature, or fs-verity/dm-verity
metadata -- so boot-manager can verify the cached copy before mounting it,
wherever the bytes physically sit. `vmlinuz` Secure Boot signing is orthogonal
and unchanged (kernel images are SB-signed regardless of this contract).

## 6. Install / upgrade trigger

A freshly installed kernel (retention rule d) must enter the boot menu
immediately, not at some later unrelated invocation. The package's post-
transaction step therefore invokes:

```text
boot-manager update
```

This is the single entrance point. It is idempotent: it reconciles the cache,
the ESP, and the boot menu against the current keep-set in one pass. The package
MUST NOT do any of that work itself.

## 7. Ownership summary

| Surface | Owner | Package may |
|---|---|---|
| `/usr/lib/kernels/<kver>.*` | package / compose | create on install, remove on upgrade |
| `/var/lib/boot-manager` (cache, overlays) | boot-manager | nothing |
| `/boot`, `/boot/efi` (ESP / XBOOTLDR) | boot-manager | nothing |
| EFI boot vars, bootloader config | boot-manager | nothing |
| running `/lib/modules/<kver>` | boot-manager (erofs + overlay mount) | nothing directly; DKMS writes via the overlay |

The contract in one line: **the package puts signed per-kernel images under
`/usr/lib/kernels/` and calls `boot-manager update`; everything else is
boot-manager's.**
