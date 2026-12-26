use std::path::Path;

use super::*;

#[test]
fn a_typed_location_is_a_uri_a_path_from_home_or_a_path() {
    let home = gio::File::for_path(glib::home_dir());
    assert!(resolve("~").equal(&home));
    assert!(resolve("~/").equal(&home));
    assert!(resolve("~/Documents/x").equal(&home.resolve_relative_path("Documents/x")));
    assert_eq!(
        resolve("/etc/hosts").path().unwrap(),
        Path::new("/etc/hosts")
    );
    assert_eq!(resolve("smb://nas/share").uri_scheme().unwrap(), "smb");
    assert_eq!(resolve("file:///etc").path().unwrap(), Path::new("/etc"));
}

#[test]
fn completion_handles_case_folds_that_change_utf8_byte_length() {
    // Kelvin sign U+212A (3 bytes) lowercases to ASCII 'k' (1 byte).
    assert_eq!(
        completion_suffix("k", &["\u{212A}нига".into()]),
        Some("нига/".into())
    );
    // Capital sharp S U+1E9E (3 bytes) lowercases to 'ß' (2 bytes).
    assert_eq!(
        completion_suffix("ß", &["\u{1E9E}x".into()]),
        Some("x/".into())
    );
    // Turkish dotted capital 'İ' (2 bytes) lowercases to "i\u{307}" (3 bytes).
    assert_eq!(
        completion_suffix("i\u{307}", &["\u{0130}ф".into()]),
        Some("ф/".into())
    );
}

#[test]
fn completion_finds_longest_common_prefix_across_matches() {
    assert_eq!(
        completion_suffix("do", &["Documents".into(), "Downloads".into()]),
        None
    );
    assert_eq!(
        completion_suffix("doc", &["Documents".into(), "Docs".into()]),
        None
    );
    assert_eq!(
        completion_suffix("pro", &["Projects".into(), "Projections".into()]),
        Some("ject".into())
    );
    assert_eq!(
        completion_suffix("proj", &["Projects".into()]),
        Some("ects/".into())
    );
}
