//! The `/etc/boot-manager.toml` parser: a full parse, defaults, and the
//! validation/typo failures that should stop an `update` before it writes.

use boot_manager::config::{parse_kernel_cmdline, Config, InitrdTier};

#[test]
fn parses_a_full_config() {
    let text = r#"
# boot-manager config
boot_root   = "/efi"
cmdline     = "root=LABEL=root ro quiet"
entry_token = "abcd1234"
timeout     = 8
logo_text   = false
extra       = 2

[initrd]
tier     = "host"
template  = ["dracut", "--kver", "{kver}", "--kmoddir", "{modules_dir}", "{output}"]
"#;
    let cfg = Config::parse(text).unwrap();
    assert_eq!(cfg.boot_root.to_str(), Some("/efi"));
    assert_eq!(cfg.cmdline.as_deref(), Some("root=LABEL=root ro quiet"));
    assert_eq!(cfg.entry_token.as_deref(), Some("abcd1234"));
    assert_eq!(cfg.timeout, 8);
    assert!(!cfg.logo_text);
    assert_eq!(cfg.extra, 2);
    assert_eq!(cfg.initrd.tier, InitrdTier::Host);
    assert_eq!(cfg.initrd.template.first().map(String::as_str), Some("dracut"));
    assert_eq!(cfg.initrd.template.last().map(String::as_str), Some("{output}"));
}

#[test]
fn empty_config_is_all_defaults() {
    let cfg = Config::parse("").unwrap();
    assert_eq!(cfg.boot_root.to_str(), Some("/boot"));
    assert_eq!(cfg.entry_token, None);
    assert_eq!(cfg.cmdline, None);
    assert_eq!(cfg.timeout, 2, "logo-text waits two seconds unless a config says otherwise");
    assert!(cfg.logo_text, "logo-text is on unless a config says otherwise");
    assert_eq!(cfg.extra, 1, "one extra booted kernel unless a config says otherwise");
    assert_eq!(cfg.initrd.tier, InitrdTier::None);
    assert!(cfg.initrd.template.is_empty());
    assert!(cfg.initrd.microcode, "early microcode is on unless a config says otherwise");
}

#[test]
fn each_microcode_keyword_parses_and_a_typo_is_refused() {
    assert!(Config::parse("[initrd]\nmicrocode = \"early\"").unwrap().initrd.microcode);
    assert!(!Config::parse("[initrd]\nmicrocode = \"none\"").unwrap().initrd.microcode);
    let err = Config::parse("[initrd]\nmicrocode = \"off\"").unwrap_err();
    assert!(err.contains("unknown microcode mode"), "{err}");
}

#[test]
fn a_hash_inside_a_value_is_not_a_comment() {
    let cfg = Config::parse("cmdline = \"root=LABEL=root ro sysrq_always_enabled=1 nz#ok\"").unwrap();
    assert_eq!(cfg.cmdline.as_deref(), Some("root=LABEL=root ro sysrq_always_enabled=1 nz#ok"));
}

#[test]
fn each_tier_keyword_parses() {
    for (kw, tier) in [("none", InitrdTier::None), ("host", InitrdTier::Host), ("thin", InitrdTier::Thin)] {
        // host needs a template to pass validation.
        let extra = if kw == "host" { "\ntemplate = [\"x\", \"{output}\"]" } else { "" };
        let cfg = Config::parse(&format!("[initrd]\ntier = \"{kw}\"{extra}")).unwrap();
        assert_eq!(cfg.initrd.tier, tier);
    }
}

#[test]
fn host_tier_without_template_is_rejected() {
    let err = Config::parse("[initrd]\ntier = \"host\"").unwrap_err();
    assert!(err.contains("template"), "{err}");
}

#[test]
fn unknown_keys_and_sections_are_rejected() {
    assert!(Config::parse("bogus = \"x\"").is_err());
    assert!(Config::parse("[nope]\nx = 1").is_err());
    assert!(Config::parse("[initrd]\nbogus = \"x\"").is_err());
}

#[test]
fn malformed_lines_and_values_are_rejected() {
    assert!(Config::parse("boot_root /boot").is_err(), "missing =");
    assert!(Config::parse("timeout = five").is_err(), "non-integer");
    assert!(Config::parse("logo_text = yes").is_err(), "not a boolean");
    assert!(Config::parse("logo_text = \"true\"").is_err(), "quoted boolean");
    assert!(Config::parse("boot_root = /boot").is_err(), "unquoted string");
    assert!(Config::parse("[initrd]\ntier = \"fancy\"").is_err(), "bad tier");
    assert!(Config::parse("[initrd]\ntemplate = \"notarray\"").is_err(), "template not array");
}

#[test]
fn empty_boot_root_is_rejected() {
    assert!(Config::parse("boot_root = \"\"").is_err());
}

/// The example in config.rs's module doc, verbatim, trailing comments and all.
#[test]
fn the_documented_example_parses() {
    let text = r#"
boot_root   = "/boot"
cmdline     = "root=LABEL=root ro"   # optional; else /etc/kernel/cmdline
entry_token = "abcd..."              # optional; else /etc/machine-id
timeout     = 5
logo_text   = true                   # loader.conf logo-text yes|no
extra       = 3
tries       = 3                      # boot-counting attempts; 0 disables

[initrd]
tier     = "host"                    # none | host | thin
template = ["dracut", "--sysroot", "{sysroot}", "--kver", "{kver}", "--kmoddir", "{modules_dir}", "{output}"]
"#;
    let cfg = Config::parse(text).unwrap();
    assert_eq!(cfg.cmdline.as_deref(), Some("root=LABEL=root ro"));
    assert_eq!(cfg.entry_token.as_deref(), Some("abcd..."));
    assert_eq!(cfg.tries, 3);
    assert!(cfg.logo_text);
    assert_eq!(cfg.initrd.tier, InitrdTier::Host);
    assert_eq!(cfg.initrd.template.len(), 8);
}

#[test]
fn a_hash_inside_a_quoted_cmdline_stays_literal_before_a_comment() {
    let cfg = Config::parse("cmdline = \"root=LABEL=r x=#1\" # note\n").unwrap();
    assert_eq!(cfg.cmdline.as_deref(), Some("root=LABEL=r x=#1"));
}

#[test]
fn a_commented_array_keeps_its_elements() {
    let cfg = Config::parse("[initrd]\ntier = \"host\"\ntemplate = [\"gen\", \"{output}\"] # two\n").unwrap();
    assert_eq!(cfg.initrd.template, ["gen", "{output}"]);
}

#[test]
fn text_after_a_value_is_an_error() {
    assert!(Config::parse("timeout = 5 6\n").is_err());
    assert!(Config::parse("boot_root = \"/efi\" oops\n").is_err());
}

/// kernel-install drops `#` lines and joins the rest; a file written for it must
/// not yield an `options` line missing everything after the first newline.
#[test]
fn a_multi_line_kernel_cmdline_is_joined() {
    let text = "# managed by the installer\nquiet\n  root=UUID=abcd rw  \n\n# end\n";
    assert_eq!(parse_kernel_cmdline(text).as_deref(), Some("quiet root=UUID=abcd rw"));
}

#[test]
fn an_empty_or_comment_only_kernel_cmdline_is_none() {
    assert_eq!(parse_kernel_cmdline(""), None);
    assert_eq!(parse_kernel_cmdline("# nothing\n  \n"), None);
}

#[test]
fn tiers_render_as_they_are_spelled_in_the_config() {
    for (tier, s) in [(InitrdTier::None, "none"), (InitrdTier::Host, "host"), (InitrdTier::Thin, "thin")] {
        assert_eq!(tier.to_string(), s);
    }
}
