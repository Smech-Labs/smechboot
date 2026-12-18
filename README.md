> **Archived.** SSINCL is closed as a standalone project and this repository is read-only. It is not deleted. Please read [ARCHIVED.md](ARCHIVED.md).

# boot-manager

Kernel and boot-entry custody for atomic, slice-based Linux systems.

A working kernel and its modules must survive package upgrades and stay
available as a fallback. clr-boot-manager solved the policy but assumes a
mutable `/usr` it can `rm -rf` into -- incompatible with a sealed, signed erofs
`/usr`. boot-manager keeps clr-boot-manager's per-type keep-set policy and
replaces the mechanism: kernels are immutable signed slices, and the manager
owns *references and boot entries*, never in-place file mutation.

What it guarantees, per kernel type and following what the user actually boots:

- the running kernel;
- the previously successfully booted kernel;
- up to X older kernels (configurable, X >= 0);
- a not-yet-booted update;
- the current version of each installed kernel package;

and -- the hard requirement -- the matching `/lib/modules/<kver>` for every one
of the above, owned by the manager rather than abandoned in `/usr`.

Full design: [docs/DESIGN.md](docs/DESIGN.md).

## Layout

```
boot-manager/    library: policy core + mechanism seams
docs/DESIGN.md   the plan
man/             boot-manager(8), boot-manager.toml(5)
systemd/         the per-boot units
```

## Build

```
cargo build --workspace
cargo test  --workspace
```

`boot-manager --version` reports the build; `-v` on any subcommand traces
what it is doing (to stderr, leaving the report on stdout untouched).

## Documentation

```
man/boot-manager.8        the command
man/boot-manager.toml.5   /etc/boot-manager.toml, the per-system config
```

Read them before installing with `make man`. Both are installed by
`make install`; `docs/DESIGN.md` and `docs/KERNEL-PACKAGE-CONTRACT.md` carry
the plan and the kernel-package layout they assume.

`SECURITY.md` is the security posture: what boot-manager trusts, why a reap can
never leave the machine unbootable, and the one gap that is still open (the
copied-out image is not verified before it is mounted).

## Install and release

The Makefile carries the packaging chores:

```
make                      # cargo build --release
make install DESTDIR=...  # binary, systemd units, docs under $(PREFIX)
make bump [NEW=x.y.z]     # bump the workspace version (default: next
                          # patch release) and commit it
make tag                  # annotated tag, refuses unless the built binary
                          # reports the manifest version and the tree is clean
make dist                 # dist/boot-manager-<version>.tar.zst + .sha256
make distcheck            # unpack that tarball elsewhere and run the suite
```

`make help` lists everything.

## Conventions

ASCII only. Author/contact: Auke Kok <sofar@foo-projects.org>.
