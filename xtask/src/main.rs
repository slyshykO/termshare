//! Host-only tasks. Never contact an SSH host or a board as part of packaging.
use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

mod audit;
mod package;
mod version;

#[derive(Parser)]
#[command(bin_name = "cargo xtask", about)]
enum Task {
    /// Check the application, xtask and RP2040 fixture lockfiles with cargo-audit.
    Audit,
    /// Build the Termshare workspace.
    Build(Profile),
    /// Run termshare or another workspace package.
    Run(Run),
    /// Test the workspace and xtask, including releases to a temporary Git remote.
    Test(Profile),
    /// Commit the workspace version and changelog, tag vX.Y.Z, then push main and all local tags.
    SetVersion {
        /// A release higher than every local release tag. Requires a clean main branch.
        #[arg(value_name = "X.Y.Z")]
        version: String,
    },
    /// Create a tested local release in target/dist without uploading or tagging.
    Publish {
        /// Also install or update the packaged files in DIR/termshare.
        #[arg(short, long, value_name = "DIR")]
        directory: Option<PathBuf>,
    },
    /// Build and test the archive, then check resource limits and repeated PTY cleanup.
    CheckRelease,
    /// Launch one Windows MCP bridge from the default WSL distribution.
    CheckWsl,
    /// Run a private OpenSSH client/server pair over stdio on Linux.
    CheckSsh,
    /// Write to a dedicated RP2040-Zero test fixture (Plink by default).
    CheckBoard {
        /// Fixture port, for example COM3.
        port: String,
        /// Exercise managed close, external access, reopen and a new keyboard turn.
        #[arg(long)]
        managed: bool,
        /// Run one Windows bridge through WSL.
        #[arg(long)]
        wsl: bool,
    },
}

#[derive(clap::Args)]
struct Profile {
    /// Use the release profile.
    #[arg(long)]
    release: bool,
}

impl Profile {
    fn command(&self, task: &str) -> Command {
        let mut command = cargo();
        command.args([task, "--locked"]);
        if self.release {
            command.arg("--release");
        }
        command
    }

    fn run(&self, task: &str, args: &[&str]) -> Result<()> {
        run(self.command(task).args(args))
    }
}

#[derive(clap::Args)]
struct Run {
    #[command(flatten)]
    profile: Profile,
    /// Package with the binary to run.
    #[arg(short, long, default_value = "termshare", value_name = "SPEC")]
    package: String,
    /// Arguments for the program. Use -- before a leading flag.
    #[arg(trailing_var_arg = true)]
    args: Vec<OsString>,
}

impl Run {
    fn command(&self) -> Command {
        let mut command = self.profile.command("run");
        command.args(["-p", &self.package, "--"]).args(&self.args);
        command
    }
}

fn cargo() -> Command {
    Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("could not launch {command:?}"))?;
    ensure!(status.success(), "{command:?} failed with {status}");
    Ok(())
}

fn mcp(args: &[&str], wsl: bool) -> Result<()> {
    ensure!(!wsl || cfg!(windows), "run the WSL check from Windows");
    let mut command = cargo();
    command
        .args(["test", "--locked", "-p", "termshare", "--test", "mcp", "--"])
        .args(args);
    if wsl {
        command.arg("--wsl");
    }
    run(&mut command)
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
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(path))?;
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
    let caller = env::current_dir()?;
    env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    match task {
        Task::Audit => audit::check(run),
        Task::Build(profile) => profile.run("build", &["--workspace"]),
        Task::Run(options) => {
            let status = options
                .command()
                .status()
                .context("could not launch cargo run")?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
            Ok(())
        }
        Task::Test(profile) => {
            profile.run("test", &["--workspace"])?;
            profile.run(
                "test",
                &[
                    "--manifest-path",
                    "xtask/Cargo.toml",
                    "--target",
                    "host-tuple",
                ],
            )
        }
        Task::SetVersion { version } => version::set_version(Path::new("."), &version),
        Task::Publish { directory } => {
            let parent = directory.map(|dir| caller.join(dir));
            package::build(false, parent.as_deref())
        }
        Task::CheckRelease => package::build(true, None),
        Task::CheckWsl => mcp(&[], true),
        Task::CheckSsh => check_ssh(),
        Task::CheckBoard { port, managed, wsl } => {
            ensure!(
                !port.is_empty() && !port.starts_with('-'),
                "specify a fixture port"
            );
            let mut args = vec!["--rp2040-zero", &port];
            if managed {
                args.push("--managed");
            }
            mcp(&args, wsl)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_subcommand_is_removed() {
        assert!(Task::try_parse_from(["xtask", "package"]).is_err());
    }

    #[test]
    fn publish_accepts_one_optional_install_parent() {
        assert!(matches!(
            Task::parse_from(["xtask", "publish"]),
            Task::Publish { directory: None }
        ));
        for flag in ["-d", "--directory"] {
            let args = ["xtask", "publish", flag, "my bin"];
            assert!(matches!(
                Task::parse_from(args),
                Task::Publish { directory: Some(dir) } if dir == Path::new("my bin")
            ));
            assert!(Task::try_parse_from(&args[..3]).is_err());
            assert!(Task::try_parse_from(["xtask", "publish", flag, ""]).is_err());
            assert!(Task::try_parse_from(["xtask", "publish", flag, "-d"]).is_err());
        }
        assert!(Task::try_parse_from(["xtask", "publish", "bin"]).is_err());
        assert!(Task::try_parse_from(["xtask", "publish", "-d", "a", "--directory", "b"]).is_err());
    }

    fn run_args(args: &[&str]) -> Vec<OsString> {
        let Task::Run(options) =
            Task::parse_from(["xtask", "run"].into_iter().chain(args.iter().copied()))
        else {
            unreachable!()
        };
        options.command().get_args().map(OsString::from).collect()
    }

    #[test]
    fn run_defaults_to_termshare_and_preserves_program_arguments() {
        assert_eq!(run_args(&[]), ["run", "--locked", "-p", "termshare", "--"]);
        let args = [
            "run",
            "--name",
            "board",
            "--",
            "my program",
            "",
            "--release",
            "-p",
        ];
        let mut expected = vec!["run", "--locked", "-p", "termshare", "--"];
        expected.extend(args);
        assert_eq!(run_args(&args), expected);
        assert_eq!(
            run_args(&["--", "--help"]),
            ["run", "--locked", "-p", "termshare", "--", "--help"]
        );
    }

    #[test]
    fn run_accepts_both_package_flags_and_release() {
        for flag in ["-p", "--package"] {
            assert_eq!(
                run_args(&[flag, "termshare-serial", "--release", "--", "--version"]),
                [
                    "run",
                    "--locked",
                    "--release",
                    "-p",
                    "termshare-serial",
                    "--",
                    "--version"
                ]
            );
        }
    }
}
