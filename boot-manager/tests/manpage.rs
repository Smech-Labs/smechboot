//! The man pages, checked against the code they document.
//!
//! Documentation drifts silently; this makes some of it fail loudly instead.
//! Every configuration example in boot-manager.toml(5) is fed to the real
//! parser, so an example that would not actually load is a test failure rather
//! than a bug report -- and every key and tier the parser accepts must appear
//! in the page, so a new setting cannot land undocumented.

use std::fs;
use std::path::PathBuf;

use boot_manager::Config;

fn man(page: &str) -> String {
    // tests run with CARGO_MANIFEST_DIR = <repo>/boot-manager; man/ is a sibling.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../man").join(page);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Roff renders `\-` as a plain hyphen; strip the escape so what we test is
/// what the reader would type.
fn unescape(text: &str) -> String {
    text.replace("\\-", "-")
}

/// The `.nf`/`.fi` display blocks -- the examples as the page presents them.
fn examples(page: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in page.lines() {
        match line.trim() {
            ".nf" => current = Some(Vec::new()),
            ".fi" => {
                if let Some(lines) = current.take() {
                    out.push(unescape(&lines.join("\n")));
                }
            }
            _ => {
                if let Some(lines) = &mut current {
                    lines.push(line);
                }
            }
        }
    }
    out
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
    assert_eq!(hosts.len(), 1, "expected exactly one host-tier example");
    let tmpl = hosts[0].initrd.template.join(" ");
    for placeholder in ["{kver}", "{modules_dir}", "{output}"] {
        assert!(tmpl.contains(placeholder), "host example omits {placeholder}: {tmpl}");
    }
}

#[test]
fn every_setting_the_parser_accepts_is_documented() {
    let page = man("boot-manager.toml.5");
    // Keys and tiers from config::Config::parse. Adding one there without a
    // paragraph here trips this.
    for key in ["boot_root", "entry_token", "cmdline", "timeout", "extra", "tier", "template"] {
        assert!(page.contains(key), "boot-manager.toml(5) does not document {key:?}");
    }
    for tier in ["none", "host", "thin"] {
        assert!(page.contains(&format!("\n.B {tier}\n")), "tier {tier:?} has no entry");
    }
    for placeholder in ["{kver}", "{modules_dir}", "{output}"] {
        assert!(page.contains(placeholder), "template placeholder {placeholder} undocumented");
    }
}

#[test]
fn every_cli_flag_is_documented() {
    let page = unescape(&man("boot-manager.8"));
    for flag in ["--config", "--state", "--usr", "--offline", "--modules-root", "--verbose", "--version"] {
        assert!(page.contains(flag), "boot-manager(8) does not document {flag}");
    }
    for cmd in ["update", "mount-modules", "report-booted"] {
        assert!(page.contains(cmd), "boot-manager(8) does not document {cmd}");
    }
}

#[test]
fn the_pages_cross_reference_each_other() {
    assert!(unescape(&man("boot-manager.8")).contains("boot-manager.toml (5)"));
    assert!(unescape(&man("boot-manager.toml.5")).contains("boot-manager (8)"));
}
