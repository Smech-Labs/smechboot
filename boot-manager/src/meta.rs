//! The `<kver>.meta` sidecar: a two-key TOML carrying `type` and `release`.
//!
//! Shared by the `/usr` source (which reads the package's sidecar) and the
//! durable cache (which persists its own copy, so listing the cache needs no
//! access to `/usr`). Parsed and rendered by hand -- two keys are not worth a
//! TOML dependency. `#` comments, full-line or after a value, and blank lines
//! are ignored, and unknown keys are tolerated so the contract can gain keys
//! without breaking older readers.

use std::path::Path;

/// Read and parse a `.meta` file, or `None` when it is not there -- which is how
/// both listers skip a kernel whose sidecar is absent (mid-transaction in
/// `/usr`, half-imported or half-reaped in the cache) without a separate stat.
/// `Err` carries the path; the caller applies its own [`crate::Error`] variant.
pub fn read(path: &Path) -> Result<Option<(String, u64)>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    parse(&text).map(Some).map_err(|m| format!("{}: {m}", path.display()))
}

/// Parse a `.meta` body into `(type, release)`. `Err` is a bare human reason;
/// the caller prepends the file path for context.
pub fn parse(text: &str) -> Result<(String, u64), String> {
    let mut ktype = None;
    let mut release = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, val) = line.split_once('=').ok_or("expected `key = value`")?;
        let val = strip_comment(val.trim())?;
        match key.trim() {
            "type" => {
                let s = val
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or("`type` must be a quoted string")?;
                ktype = Some(s.to_string());
            }
            "release" => {
                release = Some(val.parse::<u64>().map_err(|_| "`release` must be a non-negative integer")?);
            }
            _ => {}
        }
    }
    Ok((ktype.ok_or("missing `type`")?, release.ok_or("missing `release`")?))
}

/// Render `(type, release)` in the package's sidecar format -- the inverse of
/// [`parse`], used by the cache to persist a kernel's metadata.
pub fn render(ktype: &str, release: u64) -> String {
    format!("type = \"{ktype}\"\nrelease = {release}\n")
}

/// A trimmed value with any trailing `# comment` removed. A quoted string or
/// an array of them ends at its closing delimiter, so a `#` inside the quotes
/// stays literal -- a kernel cmdline may carry one.
pub(crate) fn strip_comment(val: &str) -> Result<&str, &'static str> {
    let end = match val.as_bytes().first() {
        Some(b'"') => val[1..].find('"').map(|i| i + 2),
        Some(b'[') => {
            let mut quoted = false;
            val.char_indices().find_map(|(i, c)| match c {
                '"' => {
                    quoted = !quoted;
                    None
                }
                ']' if !quoted => Some(i + 1),
                _ => None,
            })
        }
        _ => return Ok(val.split('#').next().unwrap_or_default().trim_end()),
    };
    let Some(end) = end else { return Ok(val) };
    let rest = val[end..].trim_start();
    if rest.is_empty() || rest.starts_with('#') {
        Ok(&val[..end])
    } else {
        Err("unexpected text after the value")
    }
}
