//! Package the release executables Cargo actually built for this host.
mod archive;
mod cli;
mod resources;
mod smoke;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const EXE: &str = if cfg!(windows) {
    "termshare.exe"
} else {
    "termshare"
};
const SERIAL: &str = if cfg!(windows) {
    "termshare-serial.exe"
} else {
    "termshare-serial"
};
const DOCS: [&str; 4] = [
    "usage.md",
    "codex.toml",
    "troubleshooting.md",
    "release-checks.md",
];
const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("could not launch {cmd:?}"))?;
    ensure!(
        result.status.success(),
        "{cmd:?} failed with {}",
        result.status
    );
    Ok(String::from_utf8(result.stdout)?.trim_end().to_owned())
}

fn compile(host: &str) -> Result<(PathBuf, PathBuf, BTreeSet<String>)> {
    let messages = output(crate::cargo().args([
        "build",
        "--locked",
        "--release",
        "--target",
        host,
        "-p",
        "termshare",
        "-p",
        "termshare-serial",
        "--bins",
        "--message-format",
        "json-render-diagnostics",
    ]))?;
    let mut binary = None;
    let mut serial = None;
    let mut ids = BTreeSet::new();
    for line in messages.lines() {
        let item: Value = serde_json::from_str(line)?;
        if item["reason"] == "compiler-artifact" {
            ids.insert(
                item["package_id"]
                    .as_str()
                    .context("missing Cargo package ID")?
                    .to_owned(),
            );
            if let Some(path) = item["executable"].as_str() {
                match item["target"]["name"].as_str() {
                    Some("termshare") => binary = Some(PathBuf::from(path)),
                    Some("termshare-serial") => serial = Some(PathBuf::from(path)),
                    _ => {}
                }
            }
        }
    }
    Ok((
        binary.context("Cargo did not produce the native binary")?,
        serial.context("Cargo did not produce termshare-serial")?,
        ids,
    ))
}

#[derive(Deserialize)]
struct Metadata {
    workspace_members: BTreeSet<String>,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    license: Option<String>,
    license_file: Option<PathBuf>,
}

fn license_files(pkg: &Package) -> Result<BTreeSet<PathBuf>> {
    let dir = pkg
        .manifest_path
        .parent()
        .context("missing crate directory")?;
    let mut paths = BTreeSet::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().to_ascii_uppercase();
        if ["LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            && file.path().is_file()
        {
            paths.insert(file.path());
        }
    }
    if let Some(path) = &pkg.license_file {
        paths.insert(dir.join(path));
    }
    ensure!(!paths.is_empty(), "Missing license text for {}", pkg.id);
    Ok(paths)
}

// Cargo metadata also lists dev dependencies and other targets. Restrict it
// to the actual compiler artifacts, including build scripts and proc macros.
fn notices(metadata: Metadata, compiled: &BTreeSet<String>) -> Result<String> {
    let packages: HashMap<_, _> = metadata.packages.iter().map(|p| (&p.id, p)).collect();
    let mut text = String::from(
        "Termshare third-party notices\nThe following notices apply to their respective dependencies.\n",
    );
    // The adapted monitor is a workspace member, excluded from the loop below.
    text.push_str("\ntermshare-serial includes code adapted from https://github.com/dhylands/serial-monitor\n");
    text.push_str(include_str!("../../crates/termshare-serial/LICENSE"));
    for id in compiled.difference(&metadata.workspace_members) {
        let pkg = packages
            .get(id)
            .with_context(|| format!("Missing Cargo metadata for {id}"))?;
        let license = pkg.license.as_deref().unwrap_or("see below");
        text.push_str(&format!(
            "\n{}\n{} {}  {license}\n",
            "=".repeat(72),
            pkg.name,
            pkg.version
        ));
        for path in license_files(pkg)? {
            let name = path
                .file_name()
                .context("missing license filename")?
                .to_string_lossy();
            let content = fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?;
            text.push_str(&format!(
                "\n{name}\n{}\n",
                content.replace("\r\n", "\n").replace('\r', "\n")
            ));
        }
    }
    Ok(text)
}

fn archive_name(version: &str, host: &str) -> String {
    let name: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._+-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{name}-{host}.{}", archive::EXTENSION)
}

pub(super) fn build(check_resources: bool, install_parent: Option<&Path>) -> Result<()> {
    let rustc = output(Command::new("rustc").arg("-vV"))?;
    let host = rustc
        .lines()
        .find_map(|s| s.strip_prefix("host: "))
        .context("missing rustc host")?;
    let (binary, serial, ids) = compile(host)?;
    let version = output(Command::new(&binary).arg("--version"))?;
    println!(
        "{version} on {host}, {} bytes, {} crates",
        binary.metadata()?.len() + serial.metadata()?.len(),
        ids.len()
    );

    let metadata = output(crate::cargo().args([
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--filter-platform",
        host,
    ]))?;
    let dest = Path::new("target/dist");
    fs::create_dir_all(dest)?;
    // Keep staging on the destination filesystem so failed smoke tests leave
    // existing archives alone and each finished file can be renamed in place.
    let work = tempfile::tempdir_in(dest)?;
    let stage = work.path().join("package");
    fs::create_dir(&stage)?;
    fs::copy(&binary, stage.join(EXE))?;
    fs::copy(&serial, stage.join(SERIAL))?;
    for doc in DOCS {
        fs::copy(Path::new("docs").join(doc), stage.join(doc))?;
    }
    fs::write(
        stage.join(NOTICES),
        notices(serde_json::from_str(&metadata)?, &ids)?,
    )?;
    let name = archive_name(&version, host);
    let path = work.path().join(&name);
    archive::pack(&stage, &path)?;
    let install = tempfile::tempdir()?;
    archive::extract(&path, install.path())?;
    smoke::check(install.path(), &version)?;
    if check_resources {
        resources::check(install.path())?;
    }

    let checksum = format!("{name}.sha256");
    let digest = Sha256::digest(fs::read(&path)?);
    let mut line = String::new();
    for byte in digest {
        write!(line, "{byte:02x}")?;
    }
    writeln!(line, "  {name}")?;
    fs::write(work.path().join(&checksum), &line)?;
    fs::rename(path, dest.join(&name))?;
    fs::rename(work.path().join(&checksum), dest.join(checksum))?;
    print!("{line}");
    if let Some(parent) = install_parent {
        let app = parent.join("termshare");
        archive::install(install.path(), &app)
            .with_context(|| format!("could not install into {}", app.display()))?;
        println!("Installed release in {}", app.display());
    }
    Ok(())
}
