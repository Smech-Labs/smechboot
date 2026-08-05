# boot-manager -- build, install, release.
#
# Cargo already builds and tests; what it does not do is the release chore:
# stamping a tag, rolling a reproducible tarball, and dropping the binary and
# its systemd units into a DESTDIR for a package to pick up. That is all this
# file is for. `make help` lists the targets.
#
# The version is read from the workspace manifest -- the single source of truth
# the binary's own --version reports -- so nothing here can drift from it, and
# `version-check` proves that for the built binary before a tag is cut.

NAME    := boot-manager
VERSION := $(shell sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)

PREFIX  ?= /usr
BINDIR  ?= $(PREFIX)/bin
UNITDIR ?= $(PREFIX)/lib/systemd/system
MANDIR  ?= $(PREFIX)/share/man
DOCDIR  ?= $(PREFIX)/share/doc/$(NAME)

CARGO   ?= cargo
INSTALL ?= install
DISTDIR ?= dist
TARBALL := $(DISTDIR)/$(NAME)-$(VERSION).tar.zst

.PHONY: all build test clippy clean install man dist distcheck \
        tag bump version version-check help

all: build

build:
	$(CARGO) build --workspace --release

test:
	$(CARGO) test --workspace

# No fmt target: this tree is hand-formatted (wider than rustfmt's default and
# not reproducible from any max_width), so `cargo fmt --check` would fail on
# every file. Adopting rustfmt is a reformat-the-world decision, not a chore.
clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

clean:
	$(CARGO) clean
	rm -rf $(DISTDIR)

# --- install ----------------------------------------------------------------

install: build
	$(INSTALL) -D -m 0755 target/release/$(NAME) $(DESTDIR)$(BINDIR)/$(NAME)
	for unit in systemd/*.service; do \
		$(INSTALL) -D -m 0644 $$unit $(DESTDIR)$(UNITDIR)/$${unit#systemd/} || exit 1; \
	done
	$(INSTALL) -D -m 0644 man/$(NAME).8 $(DESTDIR)$(MANDIR)/man8/$(NAME).8
	$(INSTALL) -D -m 0644 man/$(NAME).toml.5 $(DESTDIR)$(MANDIR)/man5/$(NAME).toml.5
	$(INSTALL) -D -m 0644 README.md $(DESTDIR)$(DOCDIR)/README.md
	$(INSTALL) -D -m 0644 COPYING $(DESTDIR)$(DOCDIR)/COPYING

# Read them before installing them. `cargo test` checks that the pages agree
# with the parser and the CLI; this checks they still read like man pages.
man:
	@for page in man/*.[0-9]; do man -l $$page || exit 1; done

# --- release ----------------------------------------------------------------

version:
	@echo $(VERSION)

# The 0.0.2 release shipped a manifest whose package still pinned the previous
# version, so the binary and the tag disagreed. Cutting a tag now goes through
# the built binary and refuses when they differ.
version-check: build
	@got=$$(./target/release/$(NAME) --version); \
	want="$(NAME) $(VERSION)"; \
	if [ "$$got" != "$$want" ]; then \
		echo "version mismatch: manifest says '$$want', binary says '$$got'" >&2; \
		exit 1; \
	fi; \
	echo "$$got"

# make bump NEW=0.0.3 -- edit the workspace version and commit it. Tag after.
bump:
	@test -n "$(NEW)" || { echo "usage: make bump NEW=<version>" >&2; exit 1; }
	@git diff --quiet -- Cargo.toml || { echo "Cargo.toml has uncommitted changes" >&2; exit 1; }
	sed -i 's/^version = "$(VERSION)"$$/version = "$(NEW)"/' Cargo.toml
	$(MAKE) --no-print-directory version | grep -qx '$(NEW)' \
		|| { echo "bump did not take; check Cargo.toml" >&2; exit 1; }
	git commit -m "release: $(NEW)" Cargo.toml
	@echo "now: make test && make tag"

# Tags are the bare version -- 0.0.2 and onward. (v0.0.1 predates the rule.)
tag: version-check
	@git diff --quiet && git diff --cached --quiet \
		|| { echo "working tree is dirty; commit first" >&2; exit 1; }
	@if git rev-parse -q --verify refs/tags/$(VERSION) >/dev/null; then \
		echo "tag $(VERSION) already exists" >&2; exit 1; \
	fi
	git tag -a $(VERSION) -m "release: $(VERSION)"
	@echo "tagged $(VERSION); next: make dist"

# --- dist -------------------------------------------------------------------

dist: $(TARBALL)

# git archive, so the tarball is exactly the committed tree: no target/, no
# stray scratch files, and byte-identical for anyone who re-rolls it from the
# same commit. It archives HEAD, so uncommitted work is silently absent --
# hence the warning.
$(TARBALL): FORCE
	@git diff --quiet && git diff --cached --quiet \
		|| echo "warning: tree is dirty; archiving HEAD, not the working tree" >&2
	@mkdir -p $(DISTDIR)
	git archive --format=tar --prefix=$(NAME)-$(VERSION)/ HEAD | zstd -19 -T0 -f -o $@
	cd $(DISTDIR) && sha256sum $(notdir $@) > $(notdir $@).sha256
	@echo "wrote $@"

# Prove the tarball is self-sufficient: unpack it somewhere else and run the
# suite from there. Catches a file that only ever existed untracked.
distcheck: dist
	@tmp=$$(mktemp -d) || exit 1; \
	trap 'rm -rf "$$tmp"' EXIT; \
	tar -C "$$tmp" -xf $(TARBALL) || exit 1; \
	$(MAKE) -C "$$tmp/$(NAME)-$(VERSION)" test || exit 1; \
	echo "distcheck ok: $(TARBALL)"

FORCE:

help:
	@echo "boot-manager $(VERSION)"
	@echo
	@echo "  build          cargo build --release"
	@echo "  test           cargo test --workspace"
	@echo "  clippy         lint, warnings as errors"
	@echo "  install        DESTDIR/PREFIX install: binary, units, man pages, docs"
	@echo "  man            render both man pages to a terminal"
	@echo "  version        print the manifest version"
	@echo "  version-check  assert the built binary agrees with the manifest"
	@echo "  bump NEW=x.y.z bump the workspace version and commit it"
	@echo "  tag            annotated tag $(VERSION), clean tree only"
	@echo "  dist           $(TARBALL) + .sha256"
	@echo "  distcheck      unpack the tarball elsewhere and run the suite"
	@echo "  clean          cargo clean, remove $(DISTDIR)/"
