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
crates/boot-manager/   library: policy core + mechanism seams
docs/DESIGN.md         the plan
```

## Build

```
cargo build --workspace
cargo test  --workspace
```

## Conventions

ASCII only. Author/contact: Auke Kok <sofar@foo-projects.org>.
