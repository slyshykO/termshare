use super::{Edit, git, release_key, tag_version};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};
use time::OffsetDateTime;

fn changes_since_release(root: &Path, newline: &str) -> Result<String> {
    // All release tags constrain version numbers, but only an ancestor can
    // provide a baseline for this branch's changes.
    let tags = git(root, &["tag", "--list", "--merged", "HEAD"])?;
    let range = tags
        .lines()
        .filter_map(|tag| Some((release_key(tag_version(tag))?, tag)))
        .max()
        .map_or_else(
            || "HEAD".to_owned(),
            |(_, tag)| format!("refs/tags/{tag}..HEAD"),
        );
    let log = git(
        root,
        &[
            "log",
            "--reverse",
            "--no-merges",
            "--no-show-signature",
            "--format=%s",
            &range,
            "--",
        ],
    )?;
    if log.is_empty() {
        return Ok("- No additional changes recorded.".to_owned());
    }
    Ok(log
        .lines()
        .map(|subject| format!("- {subject}"))
        .collect::<Vec<_>>()
        .join(newline))
}

pub(super) fn edit(root: &Path, version: &str) -> Result<Edit> {
    let path = root.join("CHANGELOG.md");
    let before = fs::read_to_string(&path).context("reading CHANGELOG.md")?;
    let newline = if before.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    // Only level-two headings delimit releases. Keep the introduction, nested
    // headings, handwritten notes and previous releases in their original form.
    let mut start = None;
    let mut end = before.len();
    let mut offset = 0;
    for line in before.split_inclusive('\n') {
        if let Some(title) = line.trim_end().strip_prefix("## ") {
            if title == "Unreleased" {
                ensure!(start.is_none(), "Duplicate ## Unreleased in CHANGELOG.md");
                start = Some(offset + line.trim_end().len());
            } else {
                ensure!(
                    start.is_some(),
                    "Expected ## Unreleased first in CHANGELOG.md"
                );
                ensure!(
                    title.split_whitespace().next() != Some(version),
                    "CHANGELOG.md already contains {version}"
                );
                end = end.min(offset);
            }
        }
        offset += line.len();
    }
    let start = start.context("Missing ## Unreleased in CHANGELOG.md")?;
    let notes = before[start..end].trim_matches(['\r', '\n']);
    let notes = if notes.trim().is_empty() {
        changes_since_release(root, newline)?
    } else {
        notes.to_owned()
    };
    let date = OffsetDateTime::now_utc().date();
    let gap = format!("{newline}{newline}");
    let mut after = format!(
        "{}{gap}## {version} - {date}{gap}{notes}{newline}",
        &before[..start]
    );
    if end < before.len() {
        after.push_str(newline);
        after.push_str(&before[end..]);
    }
    Ok(Edit {
        path,
        before,
        after,
    })
}
