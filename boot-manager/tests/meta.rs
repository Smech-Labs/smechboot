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
