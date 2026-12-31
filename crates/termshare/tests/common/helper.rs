use std::process::Stdio;
use std::{path::PathBuf, sync::OnceLock};

// Cargo exposes CARGO_BIN_EXE only to integration tests in the owning
// package. Unit tests run under a hashed directory, not next to the helper.
pub fn helper_path() -> &'static PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let result = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "-p",
                "termshare-serial",
                "--message-format=json-render-diagnostics",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .find_map(|line| {
                let message: serde_json::Value = serde_json::from_str(line).ok()?;
                if message["target"]["name"] != "termshare-serial" {
                    return None;
                }
                Some(PathBuf::from(message["executable"].as_str()?))
            })
            .expect("cargo did not report the helper path")
    })
}
