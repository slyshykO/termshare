use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn git_version() -> Option<String> {
    // An unpacked source archive may itself be inside an unrelated checkout.
    if !Path::new("../../.git").exists() {
        return None;
    }

    // Resolve worktree-specific HEAD/index and shared refs through Git.
    let paths = git(&[
        "rev-parse",
        "--git-path",
        "HEAD",
        "--git-path",
        "index",
        "--git-path",
        "refs/heads",
        "--git-path",
        "refs/tags",
        "--git-path",
        "packed-refs",
    ])?;
    for path in paths.lines().filter(|path| Path::new(path).exists()) {
        println!("cargo:rerun-if-changed={path}");
    }

    // Unstaged edits anywhere in the workspace can change the dirty suffix.
    if let Some(files) = git(&["ls-files", "-z", "--", "../.."]) {
        for path in files.split_terminator('\0') {
            if !path.contains(['\r', '\n']) {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }

    git(&["describe", "--tags", "--dirty=+", "--always"])
}

fn main() {
    let version = git_version();
    let version = version
        .as_deref()
        .map(str::trim_end)
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    println!("cargo:rustc-env=GIT_VERSION={version}");
}
