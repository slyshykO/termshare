use std::process::Command;

#[test]
fn bridge_diagnostics_stay_off_stdout() {
    for label in ["codex", "invalid label"] {
        let output = Command::new(env!("CARGO_BIN_EXE_termshare"))
            .args(["mcp", "--label", label])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}
