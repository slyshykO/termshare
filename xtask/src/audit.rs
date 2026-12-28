//! Audit the three independent Cargo workspaces from the repository root.
use anyhow::{Context, Result, ensure};
use std::process::Command;

const LOCKFILES: [&str; 3] = [
    "Cargo.lock",
    "xtask/Cargo.lock",
    "hardware/rp2040-zero/Cargo.lock",
];

pub fn check(mut run: impl FnMut(&mut Command) -> Result<()>) -> Result<()> {
    run(crate::cargo().args(["audit", "--version"])).context(
        "Install cargo-audit with `cargo install cargo-audit --locked --version 0.23.0 --no-default-features` and ensure it is on PATH",
    )?;

    let mut failed = Vec::new();
    let mut refreshed = false;
    for file in LOCKFILES {
        let mut command = crate::cargo();
        command.args(["audit", "--file", file]);
        // Reuse the advisory database after a successful online check.
        if refreshed {
            command.arg("--no-fetch");
        }
        if let Err(error) = run(&mut command) {
            eprintln!("{error:#}");
            failed.push(file);
        } else {
            refreshed = true;
        }
    }
    ensure!(failed.is_empty(), "Audit failed for {}", failed.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tool_reports_install_command() {
        let result = check(|_| anyhow::bail!("command unavailable"));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("cargo install cargo-audit")
        );
    }

    #[test]
    fn scans_all_lockfiles_and_propagates_failures() {
        let mut calls = Vec::new();
        let result = check(|command| {
            calls.push(command.get_args().map(|a| a.to_owned()).collect::<Vec<_>>());
            ensure!(calls.len() != 3, "audit failed");
            Ok(())
        });
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0], ["audit", "--version"]);
        assert_eq!(calls[1], ["audit", "--file", "Cargo.lock"]);
        assert_eq!(
            calls[2],
            ["audit", "--file", "xtask/Cargo.lock", "--no-fetch"]
        );
        assert_eq!(
            calls[3],
            [
                "audit",
                "--file",
                "hardware/rp2040-zero/Cargo.lock",
                "--no-fetch"
            ]
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "Audit failed for xtask/Cargo.lock"
        );
    }
}
