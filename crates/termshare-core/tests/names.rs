use termshare_core::ids::is_valid_name;

#[test]
fn accepts_ascii_aliases_up_to_48_bytes() {
    for name in ["a", "Board_2-test", &"Z".repeat(48)] {
        assert!(is_valid_name(name), "{name:?}");
    }
}

#[test]
fn rejects_invalid_names_and_control_characters() {
    for name in [
        "",
        "-a",
        "_a",
        "0a",
        "a.b",
        "a b",
        "a\n",
        "a\x1b",
        "é",
        "aé",
        &"a".repeat(49),
    ] {
        assert!(!is_valid_name(name), "{name:?}");
    }
}
