use super::*;
use tempfile::TempDir;

const REMOTE: &str = ".git/origin.git";
const MEMBER: &str = "[package]\nname = 'demo'\nversion.workspace = true\n";
const CHANGELOG: &str = "# Changelog\r\n\r\n## Unreleased\r\n\r\n\
    ### Fixed\r\n\r\n- Keep UTF-8 output intact.\r\n\r\n\
    ## 0.1.0 - 2026-01-02\r\n\r\n- Initial release.\r\n";

pub(super) fn isolate(command: &mut Command) {
    // Limit every Git invocation, including the release itself, to the fixture.
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG",
    ] {
        command.env_remove(key);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_ALLOW_PROTOCOL", "file");
}

fn manifest(version: &str) -> String {
    format!(
        "[workspace]\r\nmembers = ['crates/demo', 'crates/core']\r\n\
        [workspace.package]\r\nversion = '{version}' # release\r\n\
        [workspace.dependencies.example]\r\nversion = '7.0.0'\r\n"
    )
}

fn lockfile(version: &str) -> String {
    format!(
        "version = 4\n\n\
        [[package]]\nname = \"demo\"\nversion = \"{version}\"\n\n\
        [[package]]\nname = \"demo\"\nversion = \"1.0.0\"\nsource = \"registry+https://example.invalid\"\n\n\
        [[package]]\nname = \"core\"\nversion = \"{version}\"\n"
    )
}

fn fixture() -> Result<TempDir> {
    let dir = tempfile::Builder::new()
        .prefix("termshare release ")
        .tempdir()?;
    let root = dir.path();
    let run = |args: &[&str]| git(root, args);
    run(&["init", "-b", "main"])?;
    run(&["config", "user.name", "Release Test"])?;
    run(&["config", "user.email", "release@example.invalid"])?;
    run(&["config", "core.autocrlf", "false"])?;
    run(&["config", "status.showUntrackedFiles", "no"])?;
    run(&["init", "--bare", REMOTE])?;
    run(&["remote", "add", "origin", REMOTE])?;
    for name in ["demo", "core"] {
        let path = root.join("crates").join(name);
        fs::create_dir_all(&path)?;
        fs::write(path.join("Cargo.toml"), MEMBER.replace("demo", name))?;
    }
    fs::create_dir(root.join("xtask"))?;
    fs::write(
        root.join("xtask/Cargo.toml"),
        "[package]\nname = 'xtask'\nversion = '0.1.0'\n[workspace]\n",
    )?;
    fs::write(root.join("Cargo.toml"), manifest("0.1.0"))?;
    fs::write(root.join("Cargo.lock"), lockfile("0.1.0"))?;
    fs::write(root.join("CHANGELOG.md"), CHANGELOG)?;
    run(&["add", "."])?;
    run(&["commit", "-m", "Fixture"])?;
    run(&["push", "-u", "origin", "main"])?;
    for tag in ["0.1.0", "v0.9.9", "preview"] {
        run(&["tag", tag])?;
    }
    Ok(dir)
}

fn reject(root: &Path, version: &str, message: &str) -> Result<()> {
    let snapshot = || -> Result<_> {
        Ok((
            git(root, &["show-ref"])?,
            git(root, &["status", "--porcelain", "-uall"])?,
            git(&root.join(REMOTE), &["show-ref"])?,
            fs::read(root.join("Cargo.toml"))?,
            fs::read(root.join("Cargo.lock"))?,
            fs::read(root.join("CHANGELOG.md"))?,
        ))
    };
    let before = snapshot()?;
    let error = set_version(root, version).unwrap_err();
    assert!(error.to_string().contains(message), "{error:#}");
    assert_eq!(
        snapshot()?,
        before,
        "rejected release changed checkout or refs"
    );
    Ok(())
}

#[test]
fn only_canonical_cargo_release_versions_are_accepted() {
    for version in [
        "v1.0.0",
        "1.2",
        "1.2.3.4",
        "1.2.3-beta",
        "01.2.3",
        "1.0.0+build",
        "1..0",
        "+1.2.3",
        "1.2.3\n",
        "18446744073709551616.0.0",
    ] {
        let error = validate(Path::new("unused"), version).unwrap_err();
        assert!(
            error.to_string().contains("Expected a release version"),
            "{version}: {error}"
        );
    }
}

#[test]
fn requires_clean_main_and_higher_release() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    let run = |args: &[&str]| git(root, args);
    reject(root, "0.1.0", "already exists")?;
    reject(root, "0.9.9", "already exists")?;
    reject(root, "0.2.0", "greater than the latest release 0.9.9")?;
    assert!(
        validate(&root.join("crates"), "1.0.0")
            .unwrap_err()
            .to_string()
            .contains("repository root")
    );
    run(&["switch", "-c", "other"])?;
    reject(root, "1.0.0", "main branch")?;
    run(&["switch", "--detach"])?;
    reject(root, "1.0.0", "main branch")?;
    run(&["switch", "main"])?;
    fs::write(root.join("new.txt"), "untracked")?;
    reject(root, "1.0.0", "clean Git checkout")?;
    fs::remove_file(root.join("new.txt"))?;
    fs::write(root.join("Cargo.toml"), manifest("0.2.0"))?;
    reject(root, "1.0.0", "clean Git checkout")?;
    run(&["add", "Cargo.toml"])?;
    reject(root, "1.0.0", "clean Git checkout")
}

#[test]
fn incomplete_lockfile_and_failed_commit_leave_no_edits() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    git(root, &["config", "commit.gpgSign", "true"])?;
    git(root, &["config", "gpg.program", "does-not-exist"])?;
    reject(root, "0.10.0", "git commit")?;
    git(root, &["config", "commit.gpgSign", "false"])?;
    fs::write(
        root.join("Cargo.lock"),
        lockfile("0.1.0").replace("core", "other"),
    )?;
    git(root, &["commit", "-am", "Incomplete lockfile"])?;
    reject(root, "0.10.0", "Missing workspace crates")?;
    fs::write(
        root.join("crates/demo/Cargo.toml"),
        "[package]\nname = 'demo'\nversion = '0.1.0'\n",
    )?;
    git(root, &["commit", "-am", "Explicit version"])?;
    reject(root, "0.10.0", "inherit the workspace version")
}

#[test]
fn pushes_release_and_all_tags_preserving_other_versions() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    let remote = root.join(REMOTE);
    git(
        root,
        &["commit", "--allow-empty", "-m", "Internal refactoring"],
    )?;
    let started = time::OffsetDateTime::now_utc().date();
    set_version(root, "0.10.0")?;
    let finished = time::OffsetDateTime::now_utc().date();
    assert_eq!(
        fs::read_to_string(root.join("Cargo.toml"))?,
        manifest("0.10.0")
    );
    assert_eq!(
        fs::read_to_string(root.join("Cargo.lock"))?,
        lockfile("0.10.0")
    );
    assert_eq!(
        fs::read_to_string(root.join("crates/demo/Cargo.toml"))?,
        MEMBER
    );
    assert_eq!(git(root, &["status", "--porcelain"])?, "");
    assert_eq!(
        git(root, &["diff", "--name-only", "HEAD^", "HEAD"])?,
        "CHANGELOG.md\nCargo.lock\nCargo.toml"
    );
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    // The local push can finish on the other side of midnight UTC.
    let expected = |date| {
        CHANGELOG.replace(
            "## Unreleased",
            &format!("## Unreleased\r\n\r\n## 0.10.0 - {date}"),
        )
    };
    assert!(
        changelog == expected(started) || changelog == expected(finished),
        "{changelog}"
    );
    assert_eq!(
        git(&remote, &["show", "v0.10.0:CHANGELOG.md"])?,
        changelog.trim_end()
    );
    assert_eq!(git(root, &["log", "-1", "--format=%s"])?, "Release v0.10.0");
    let head = git(root, &["rev-parse", "HEAD"])?;
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"])?, head);
    assert_eq!(git(&remote, &["rev-parse", "refs/tags/v0.10.0"])?, head);
    assert_eq!(
        git(&remote, &["rev-parse", "preview"])?,
        git(root, &["rev-parse", "preview"])?
    );
    Ok(())
}

#[test]
fn release_can_already_have_the_requested_version() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    fs::write(root.join("Cargo.toml"), manifest("1.0.0"))?;
    fs::write(root.join("Cargo.lock"), lockfile("1.0.0"))?;
    git(root, &["commit", "-am", "Prepare release"])?;
    set_version(root, "1.0.0")?;
    assert_eq!(
        git(root, &["diff", "--name-only", "HEAD^", "HEAD"])?,
        "CHANGELOG.md"
    );
    assert_eq!(git(root, &["log", "-1", "--format=%s"])?, "Release v1.0.0");
    Ok(())
}

#[test]
fn empty_notes_use_commits_since_the_highest_reachable_release() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    let run = |args: &[&str]| git(root, args);
    let path = root.join("CHANGELOG.md");
    fs::write(&path, "# Changelog\n\n## Unreleased\n")?;
    run(&["commit", "-am", "Before the release"])?;
    run(&["tag", "1.0.0"])?;
    run(&["switch", "-c", "side", "0.1.0"])?;
    run(&["commit", "--allow-empty", "-m", "Unmerged work"])?;
    run(&["tag", "v1.1.0"])?;
    run(&["switch", "main"])?;
    run(&["commit", "--allow-empty", "-m", "Add a command"])?;
    run(&["tag", "v1.2.0-beta"])?;
    run(&["commit", "--allow-empty", "-m", "Fix café output"])?;
    set_version(root, "1.2.0")?;
    let first = fs::read_to_string(&path)?;
    assert!(first.starts_with("# Changelog\n\n## Unreleased\n\n## 1.2.0 - "));
    assert!(first.ends_with("\n\n- Add a command\n- Fix café output\n"));
    assert!(!first.contains("Before the release") && !first.contains("Unmerged work"));

    // The new v-prefixed tag now bounds the next release, even with no commits.
    set_version(root, "1.2.1")?;
    let second = fs::read_to_string(&path)?;
    assert!(second.contains("## 1.2.1 - "));
    assert!(second.contains("- No additional changes recorded.\n\n## 1.2.0"));
    assert_eq!(second.matches("- Add a command").count(), 1);
    assert!(!second.contains("- Release v1.2.0"));
    Ok(())
}

#[test]
fn invalid_changelog_fails_before_writing_release_files() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    for (text, message) in [
        ("# Changelog\n", "Missing ## Unreleased"),
        (
            "## Unreleased\n\n## Unreleased\n",
            "Duplicate ## Unreleased",
        ),
        (
            "## Unreleased\n\n## 1.0.0 - 2026-01-02\n",
            "already contains 1.0.0",
        ),
    ] {
        fs::write(root.join("CHANGELOG.md"), text)?;
        git(root, &["commit", "-am", "Malformed changelog"])?;
        reject(root, "1.0.0", message)?;
    }
    Ok(())
}

#[test]
fn failed_push_preserves_local_release_and_remote_tags() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    let remote = root.join(REMOTE);
    let initial = git(root, &["rev-parse", "HEAD"])?;
    git(&remote, &["tag", "v0.11.0", &initial])?;
    let error = set_version(root, "0.11.0").unwrap_err();
    assert!(
        error.to_string().contains("Do not rerun set-version"),
        "{error:#}"
    );
    let pushed = git(root, &["rev-parse", "HEAD"])?;
    assert_eq!(git(&remote, &["rev-parse", "main"])?, pushed);
    assert_eq!(git(&remote, &["rev-parse", "v0.11.0"])?, initial);
    assert_eq!(git(root, &["rev-parse", "v0.11.0"])?, pushed);

    git(
        root,
        &["remote", "set-url", "--push", "origin", ".git/missing.git"],
    )?;
    let error = set_version(root, "1.0.0").unwrap_err();
    assert!(
        error.to_string().contains("Do not rerun set-version"),
        "{error:#}"
    );
    assert_eq!(
        git(root, &["rev-parse", "v1.0.0"])?,
        git(root, &["rev-parse", "HEAD"])?
    );
    assert_eq!(git(&remote, &["rev-parse", "main"])?, pushed);
    Ok(())
}
