use std::process::Command;

#[test]
fn give_rejects_invalid_durations() {
    for duration in ["0s", "301s", "60", "1m"] {
        let output = Command::new(env!("CARGO_BIN_EXE_termshare"))
            .args(["give", "uart", "6ba1409e", "--for", duration])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{duration}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("--for"));
    }
}
