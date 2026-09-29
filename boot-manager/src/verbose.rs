//! Verbose tracing (`-v`): one process-global switch and [`vlog!`], to stderr so
//! the report on stdout is the same with or without it. Global because threading
//! a sink through every seam buys nothing for one boolean; `policy` stays pure.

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
