use std::process::Command;

#[test]
fn attach_requires_a_session_even_in_view_mode() {
    let output = Command::new(env!("CARGO_BIN_EXE_termshare"))
        .args(["attach", "--view"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("<SESSION>"));
}
