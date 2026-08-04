//! Verbose tracing: one global on/off switch and the [`vlog!`] macro.
//!
//! Every subsystem narrates what it is about to do -- which kernels were found
//! and where, why each is kept or reaped, every copy, mount, ESP write and
//! generator invocation. Silent by default; `boot-manager -v` flips it on.
//!
//! Trace goes to *stderr*, so the subcommand's report on stdout stays the same
//! parseable few lines with or without `-v` (and, run from the systemd units,
//! the trace lands in the journal). One level only: this is a switch, not a
//! `-vv`/`-vvv` ladder.
//!
//! A process-global flag rather than a logger threaded through every seam: the
//! backends are plain structs behind traits, and handing each one a sink would
//! be all plumbing and no gain for a single boolean. `policy` stays out of this
//! entirely -- it is pure, so `manager` narrates its decisions instead.

use std::sync::atomic::{AtomicBool, Ordering};

static VERBOSE: AtomicBool = AtomicBool::new(false);

/// Turn tracing on or off (the CLI calls this once, from `-v`).
pub fn set(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

/// Whether tracing is on. [`vlog!`] checks this before formatting anything.
pub fn enabled() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

/// Emit one trace line to stderr, prefixed `+ `, when `-v` is in effect.
///
/// Arguments are only evaluated when tracing is on.
#[macro_export]
macro_rules! vlog {
    ($($arg:tt)*) => {
        if $crate::verbose::enabled() {
            eprintln!("+ {}", format_args!($($arg)*));
        }
    };
}
