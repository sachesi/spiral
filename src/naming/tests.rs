use super::*;

#[test]
fn a_name_longer_than_the_folder_takes_is_refused() {
    let long = "x".repeat(256);
    assert!(matches!(
        validate(&long, None, false, Some(255)),
        Verdict::Error(_)
    ));
    assert!(matches!(
        validate(&long[1..], None, false, Some(255)),
        Verdict::Ok
    ));
    // Counted in bytes, as the filesystem counts them.
    let wide = "ї".repeat(128);
    assert!(matches!(
        validate(&wide, None, true, Some(255)),
        Verdict::Error(_)
    ));
    assert!(matches!(validate(&long, None, false, None), Verdict::Ok));
}

#[test]
fn a_folder_for_several_files_is_named_after_what_they_share() {
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        common_name(&names(&["Trip 2024 - 01.jpg", "Trip 2024 - 02.jpg"])),
        "Trip 2024"
    );
    assert_eq!(common_name(&names(&["report.pdf", "report.odt"])), "report");
    assert_eq!(
        common_name(&names(&["IMG_1234.jpg", "IMG_1256.jpg"])),
        "IMG"
    );
    assert_eq!(common_name(&names(&["ab1.txt", "ab2.txt"])), "");
    assert_eq!(common_name(&names(&["one", "two"])), "");
}

#[test]
fn existing_names_warn_on_same_kind_rename_and_block_everything_else() {
    assert!(matches!(
        existing_verdict(false, false, true),
        Verdict::Warning(ref m) if m == "A file with that name already exists."
    ));
    assert!(matches!(
        existing_verdict(true, true, true),
        Verdict::Warning(ref m) if m == "A folder with that name already exists."
    ));
    assert!(matches!(
        existing_verdict(false, true, true),
        Verdict::Error(ref m) if m == "A folder with that name already exists."
    ));
    assert!(matches!(
        existing_verdict(true, false, true),
        Verdict::Error(ref m) if m == "A file with that name already exists."
    ));
    assert!(matches!(
        existing_verdict(false, false, false),
        Verdict::Error(ref m) if m == "A file with that name already exists."
    ));
    assert!(matches!(
        existing_verdict(true, true, false),
        Verdict::Error(ref m) if m == "A folder with that name already exists."
    ));
}
