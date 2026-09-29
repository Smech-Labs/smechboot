//! The two-key `<kver>.meta` sidecar parser/renderer.

use boot_manager::meta;

#[test]
fn parses_type_and_release() {
    assert_eq!(meta::parse("type = \"stable\"\nrelease = 42\n").unwrap(), ("stable".to_string(), 42));
}

#[test]
fn tolerates_comments_blanks_and_unknown_keys() {
    let text = "# vendor sidecar\n\ntype = \"lts-6.18\"\nrelease = 20260118\nfuture_key = \"ignored\"\n";
    assert_eq!(meta::parse(text).unwrap(), ("lts-6.18".to_string(), 20260118));
}

#[test]
fn accepts_tight_spacing() {
    assert_eq!(meta::parse("type=\"stable\"\nrelease=7").unwrap(), ("stable".to_string(), 7));
}

#[test]
fn rejects_missing_release() {
    assert!(meta::parse("type = \"stable\"\n").is_err());
}

#[test]
fn rejects_missing_type() {
    assert!(meta::parse("release = 1\n").is_err());
}

#[test]
fn rejects_non_integer_release() {
    assert!(meta::parse("type = \"stable\"\nrelease = notanumber\n").is_err());
}

#[test]
fn rejects_unquoted_type() {
    assert!(meta::parse("type = stable\nrelease = 1\n").is_err());
}

#[test]
fn render_round_trips_through_parse() {
    let rendered = meta::render("mainline-debug", 20260701);
    assert_eq!(meta::parse(&rendered).unwrap(), ("mainline-debug".to_string(), 20260701));
}

/// KERNEL-PACKAGE-CONTRACT.md section 3's example, verbatim: a package that
/// copies it must not abort every update.
#[test]
fn the_contract_example_parses() {
    let text = "type    = \"stable\"     # the kernel type / source-package family\n\
                release = 20260618      # monotonic ordering within the type; higher is newer\n";
    assert_eq!(meta::parse(text).unwrap(), ("stable".to_string(), 20260618));
}

#[test]
fn a_hash_inside_the_quotes_is_part_of_the_type() {
    let text = "type = \"odd#type\" # comment\nrelease = 1\n";
    assert_eq!(meta::parse(text).unwrap().0, "odd#type");
}

#[test]
fn text_after_a_quoted_value_is_rejected() {
    assert!(meta::parse("type = \"stable\" extra\nrelease = 1\n").is_err());
}
