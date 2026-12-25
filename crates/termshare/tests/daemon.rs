use std::process::Command;

#[test]
fn daemon_help_lists_lifecycle_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_termshare"))
        .args(["daemon", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for action in ["start", "serve", "status", "stop"] {
        assert!(help.contains(action), "{help}");
    }
}
