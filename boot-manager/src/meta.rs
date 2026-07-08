//! The `<kver>.meta` sidecar: a two-key TOML carrying `type` and `release`.
//!
//! Shared by the `/usr` source (which reads the package's sidecar) and the
//! durable cache (which persists its own copy, so listing the cache needs no
//! access to `/usr`). Parsed and rendered by hand -- two keys are not worth a
//! TOML dependency. Full-line `#` comments and blank lines are ignored, and
//! unknown keys are tolerated so the contract can gain keys without breaking
//! older readers.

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
        match key.trim() {
            "type" => {
                let v = val.trim();
                let s = v
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or("`type` must be a quoted string")?;
                ktype = Some(s.to_string());
            }
            "release" => {
                release = Some(
                    val.trim().parse::<u64>().map_err(|_| "`release` must be a non-negative integer")?,
                );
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
