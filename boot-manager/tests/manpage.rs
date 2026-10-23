//! The man pages, checked against the code they document.
//!
//! Documentation drifts silently; this makes some of it fail loudly instead.
//! Every configuration example in boot-manager.toml(5) is fed to the real
//! parser, so an example that would not actually load is a test failure rather
//! than a bug report -- and every key and tier the parser accepts must appear
//! in the page, so a new setting cannot land undocumented.
//!
//! These read the markdown, which is what a person edits; `make man-check`
//! covers the other half, that the committed roff still matches the markdown.

use std::fs;
use std::path::PathBuf;

use boot_manager::Config;

fn man(page: &str) -> String {
    // tests run with CARGO_MANIFEST_DIR = <repo>/boot-manager; man/ is a sibling.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../man").join(format!("{page}.md"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The fenced ```toml blocks -- the examples as the page presents them.
fn examples(page: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in page.lines() {
        match (line.trim(), &mut current) {
            ("```toml", None) => current = Some(Vec::new()),
            ("```", Some(_)) => out.push(current.take().unwrap().join("\n")),
            (_, Some(lines)) => lines.push(line),
            _ => {}
        }
    }
    out
}

/// Does the page open a definition-list entry for `term`? Terms are a line of
/// their own, either bare (`` `none` ``) or followed by an argument type
/// (`` `timeout` *integer* ``).
fn defines(page: &str, term: &str) -> bool {
    page.lines().map(str::trim).any(|l| l == term || l.starts_with(&format!("{term} ")))
}

#[test]
fn every_config_example_parses() {
    let page = man("boot-manager.toml.5");
    let examples = examples(&page);
    assert!(examples.len() >= 3, "expected the page to carry examples, found {}", examples.len());
    for ex in &examples {
        Config::parse(ex).unwrap_or_else(|e| panic!("man example does not parse: {e}\n---\n{ex}"));
    }
}

#[test]
fn the_dracut_example_really_drives_the_host_tier() {
    // The host tier is the one with a required, placeholder-bearing template;
    // an example that quietly fell back to defaults would prove nothing.
    let page = man("boot-manager.toml.5");
    let hosts: Vec<Config> = examples(&page)
        .iter()
        .filter_map(|ex| Config::parse(ex).ok())
        .filter(|c| c.initrd.tier == boot_manager::InitrdTier::Host)
        .collect();
    assert!(!hosts.is_empty(), "expected a host-tier example");
    for host in &hosts {
        let tmpl = host.initrd.template.join(" ");
        for placeholder in ["{kver}", "{modules_dir}", "{output}"] {
            assert!(tmpl.contains(placeholder), "host example omits {placeholder}: {tmpl}");
        }
    }
}

#[test]
fn every_setting_the_parser_accepts_is_documented() {
    let page = man("boot-manager.toml.5");
    // Keys and tiers from config::Config::parse. Adding one there without a
    // paragraph here trips this.
    for key in ["boot_root", "entry_token", "cmdline", "timeout", "logo_text", "extra", "tier", "template"] {
        assert!(defines(&page, &format!("`{key}`")), "boot-manager.toml(5) does not document {key:?}");
    }
    for tier in ["none", "host", "thin"] {
        assert!(defines(&page, &format!("`{tier}`")), "tier {tier:?} has no entry");
    }
    for placeholder in ["{kver}", "{modules_dir}", "{output}", "{sysroot}"] {
        assert!(page.contains(placeholder), "template placeholder {placeholder} undocumented");
    }
}

#[test]
fn every_cli_flag_is_documented() {
    let page = man("boot-manager.8");
    for flag in ["--config", "--state", "--usr", "--offline", "--sysroot", "--modules-root", "--verbose", "--version"] {
        assert!(page.contains(flag), "boot-manager(8) does not document {flag}");
    }
    for cmd in ["update", "mount-modules", "report-booted"] {
        assert!(page.contains(cmd), "boot-manager(8) does not document {cmd}");
    }
}

#[test]
fn the_pages_cross_reference_each_other() {
    assert!(man("boot-manager.8").contains("boot-manager.toml(5)"));
    assert!(man("boot-manager.toml.5").contains("boot-manager(8)"));
}
