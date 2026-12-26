use super::valid_archive_name;

#[test]
fn archive_name_rejects_empty_dots_slashes_and_bare_extensions() {
    for bad in [
        "", "   ", ".", "..", "a/b", ".zip", " .zip ", "..zip", "...zip",
    ] {
        assert!(
            !valid_archive_name(bad, ".zip"),
            "{bad:?} should be rejected"
        );
    }
    assert!(!valid_archive_name(".tar.gz", ".tar.gz"));
    assert!(!valid_archive_name(".7z", ".7z"));
    assert!(valid_archive_name("backup", ".zip"));
    assert!(valid_archive_name("backup.zip", ".zip"));
    assert!(valid_archive_name(".hidden", ".zip"));
    assert!(valid_archive_name(".hidden.zip", ".zip"));
}
