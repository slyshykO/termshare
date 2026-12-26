//! Host-only tasks. Never contact an SSH host or a board as part of packaging.
use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::{env, fs, path::Path, process::Command};

#[derive(Parser)]
#[command(name = "cargo xtask", about)]
enum Task {
    /// Build a native archive, generate notices and test the extracted program.
    Package,
    /// Package and additionally check resource limits and repeated PTY cleanup.
    CheckRelease,
    /// Launch one Windows MCP bridge from the default WSL distribution.
    CheckWsl,
    /// Run a private OpenSSH client/server pair over stdio on Linux.
    CheckSsh,
    /// Write to a dedicated RP2040-Zero test fixture through Plink.
    CheckBoard {
        /// Fixture port, for example COM3.
        port: String,
        /// Run one Windows bridge through WSL.
        #[arg(long)]
        wsl: bool,
    },
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("could not launch {program}"))?;
    ensure!(status.success(), "{program} {args:?} failed with {status}");
    Ok(())
}

fn package() -> Result<()> {
    if cfg!(windows) {
        run("py", &["-3", "build/package.py"])
    } else {
        run("python3", &["build/package.py"])
    }
}

fn mcp(args: &[&str], wsl: bool) -> Result<()> {
    ensure!(!wsl || cfg!(windows), "run the WSL check from Windows");
    let mut command = vec!["test", "--locked", "-p", "termshare", "--test", "mcp", "--"];
    command.extend_from_slice(args);
    if wsl {
        command.push("--wsl");
    }
    run("cargo", &command)
}

fn check_ssh() -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "the stdio SSH fixture requires Linux"
    );
    // OpenSSH checks the parent directories of authorized_keys. Use a private
    // subdirectory of HOME, never the user's SSH configuration or identities.
    let dir = tempfile::Builder::new()
        .prefix(".termshare-test-")
        .tempdir_in(env::var_os("HOME").context("HOME is unset")?)?;
    let root = dir.path().to_str().context("non-UTF-8 home path")?;
    ensure!(
        !root.contains(['\n', '\r', '"', '%']),
        "unsupported SSH fixture path"
    );
    for name in ["host", "id"] {
        let path = dir.path().join(name);
        run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                path.to_str().unwrap(),
            ],
        )?;
    }
    let public = fs::read_to_string(dir.path().join("host.pub"))?;
    fs::write(dir.path().join("known_hosts"), format!("fixture {public}"))?;
    fs::write(
        dir.path().join("sshd_config"),
        format!(
            "HostKey \"{root}/host\"\nAuthorizedKeysFile \"{root}/id.pub\"\n\
        PasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitRootLogin no\n\
        DisableForwarding yes\nPermitUserRC no\nLogLevel ERROR\n"
        ),
    )?;
    // The test launches ssh in this directory. The server inherits a pair of
    // pipes from ProxyCommand and never creates a listening socket.
    fs::write(
        dir.path().join("client_config"),
        "Host fixture\nProxyCommand /usr/sbin/sshd -ie -f sshd_config\n\
        IdentityFile id\nIdentitiesOnly yes\nIdentityAgent none\nBatchMode yes\n\
        UserKnownHostsFile known_hosts\nGlobalKnownHostsFile /dev/null\nStrictHostKeyChecking yes\n",
    )?;
    mcp(&["--ssh", root], false)
}

fn main() -> Result<()> {
    let task = Task::parse();
    env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    match task {
        Task::Package => package(),
        Task::CheckRelease => {
            package()?;
            run("dotnet", &["fsi", "--exec", "build/CheckResources.fsx"])
        }
        Task::CheckWsl => mcp(&[], true),
        Task::CheckSsh => check_ssh(),
        Task::CheckBoard { port, wsl } => {
            ensure!(
                !port.is_empty() && !port.starts_with('-'),
                "specify a fixture port"
            );
            mcp(&["--rp2040-zero", &port], wsl)
        }
    }
}
