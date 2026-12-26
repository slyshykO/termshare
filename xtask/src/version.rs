use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    process::Command,
};
use toml_edit::{Document, Item, Table};

mod changelog;
#[cfg(test)]
mod tests;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    #[cfg(test)]
    tests::isolate(&mut command);
    let output = command
        .current_dir(root)
        .args(args)
        .output()
        .context("could not launch git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

// Compare canonical decimal components by length, then digits. Even a tag
// larger than Cargo's u64 limit must still block a lower release.
fn release_key(version: &str) -> Option<[(usize, &str); 3]> {
    let mut parts = version.split('.');
    let numbers = [parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some()
        || numbers.iter().any(|n| {
            n.is_empty()
                || (n.len() > 1 && n.starts_with('0'))
                || !n.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return None;
    }
    Some(numbers.map(|n| (n.len(), n)))
}

fn tag_version(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

fn validate(root: &Path, version: &str) -> Result<()> {
    let target = release_key(version)
        .filter(|parts| parts.iter().all(|(_, n)| n.parse::<u64>().is_ok()))
        .context("Expected a release version X.Y.Z (for example, 0.4.2).")?;
    ensure!(
        git(root, &["rev-parse", "--show-prefix"])?.is_empty(),
        "Run set-version at the Git repository root."
    );
    ensure!(
        git(root, &["rev-parse", "--abbrev-ref", "HEAD"])? == "main",
        "set-version requires the main branch."
    );
    ensure!(
        git(
            root,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignore-submodules=none"
            ]
        )?
        .is_empty(),
        "set-version requires a clean Git checkout, including untracked files."
    );

    let tags = git(root, &["tag", "--list"])?;
    let releases = tags.lines().map(tag_version);
    ensure!(
        !releases.clone().any(|tag| tag == version),
        "Release tag v{version} or {version} already exists."
    );
    if let Some((latest, tag)) = releases
        .filter_map(|tag| Some((release_key(tag)?, tag)))
        .max()
    {
        ensure!(
            target > latest,
            "Release version {version} must be greater than the latest release {tag}."
        );
    }

    git(root, &["var", "GIT_AUTHOR_IDENT"])?;
    git(root, &["var", "GIT_COMMITTER_IDENT"])?;
    Ok(())
}

struct Edit {
    path: PathBuf,
    before: String,
    after: String,
}

// Use the original token spans so comments, quoting, and line endings survive.
fn version_range(table: &Table) -> Result<Range<usize>> {
    let span = table
        .get("version")
        .filter(|item| item.is_str())
        .and_then(Item::span)
        .context("Expected an explicit version string in the Cargo table.")?;
    Ok(span.start + 1..span.end - 1)
}

fn release_edits(root: &Path, version: &str) -> Result<[Edit; 3]> {
    let path = root.join("Cargo.toml");
    let before = fs::read_to_string(&path)?;
    let manifest = Document::parse(&before)?;
    let package = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(Item::as_table)
        .context("Expected [workspace.package] in Cargo.toml.")?;
    let mut after = before.clone();
    after.replace_range(version_range(package)?, version);
    let manifest = Edit {
        path,
        before,
        after,
    };

    let mut missing = BTreeSet::new();
    let members = git(root, &["ls-files", "-z", "--", "crates/*/Cargo.toml"])?;
    for member in members.split_terminator('\0') {
        let doc = Document::parse(fs::read_to_string(root.join(member))?)?;
        let package = doc
            .get("package")
            .with_context(|| format!("Missing [package] in {member}"))?;
        ensure!(
            package
                .get("version")
                .and_then(|v| v.get("workspace"))
                .and_then(Item::as_bool)
                == Some(true),
            "Expected {member} to inherit the workspace version."
        );
        let name = package
            .get("name")
            .and_then(Item::as_str)
            .with_context(|| format!("Missing package name in {member}"))?;
        missing.insert(name.to_owned());
    }
    ensure!(!missing.is_empty(), "No tracked workspace crates found.");

    let path = root.join("Cargo.lock");
    let before = fs::read_to_string(&path)?;
    let lock = Document::parse(&before)?;
    let packages = lock
        .get("package")
        .and_then(Item::as_array_of_tables)
        .context("Expected [[package]] entries in Cargo.lock.")?;
    let mut ranges = Vec::new();
    for package in packages {
        if !package.contains_key("source")
            && let Some(name) = package.get("name").and_then(Item::as_str)
            && missing.remove(name)
        {
            ranges.push(version_range(package)?);
        }
    }
    ensure!(
        missing.is_empty(),
        "Missing workspace crates in Cargo.lock: {missing:?}"
    );
    // Work backwards to keep earlier byte offsets valid as version lengths change.
    let mut after = before.clone();
    for range in ranges.into_iter().rev() {
        after.replace_range(range, version);
    }
    Ok([
        manifest,
        Edit {
            path,
            before,
            after,
        },
        changelog::edit(root, version)?,
    ])
}

pub fn set_version(root: &Path, version: &str) -> Result<()> {
    validate(root, version)?;
    let head = git(root, &["rev-parse", "HEAD"])?;
    let tag = format!("v{version}");
    let edits = release_edits(root, version)?;
    let commit = || -> Result<()> {
        for edit in &edits {
            if edit.before != edit.after {
                fs::write(&edit.path, &edit.after)?;
                println!("Updated {}", edit.path.display());
            }
        }
        git(
            root,
            &[
                "commit",
                "--only",
                "-m",
                &format!("Release {tag}"),
                "--",
                "Cargo.toml",
                "Cargo.lock",
                "CHANGELOG.md",
            ],
        )?;
        Ok(())
    };
    if let Err(error) = commit() {
        // A hook may have edited the files itself. Only undo our own writes.
        if git(root, &["rev-parse", "HEAD"])? == head {
            for edit in edits {
                if edit.before != edit.after
                    && fs::read_to_string(&edit.path).as_ref().ok() == Some(&edit.after)
                {
                    fs::write(edit.path, edit.before)?;
                }
            }
        }
        return Err(error);
    }

    git(root, &["tag", &tag])
        .with_context(|| format!("Release commit exists locally, but tagging {tag} failed."))?;
    println!("Created release commit and tag {tag}");
    git(root, &["push"])
        .and_then(|_| git(root, &["push", "--tags"]))
        .with_context(|| format!(
            "Release commit and tag {tag} exist locally, but pushing failed. Resolve the Git error, \
             then retry git push and git push --tags. Do not rerun set-version for this release."
        ))?;
    println!("Pushed release commit and tags for {tag}");
    Ok(())
}
