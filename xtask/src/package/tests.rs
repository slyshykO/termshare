use super::*;

fn release_files() -> Result<tempfile::TempDir> {
    let source = tempfile::tempdir()?;
    for name in [EXE, SERIAL, NOTICES].into_iter().chain(DOCS) {
        fs::write(source.path().join(name), name)?;
    }
    Ok(source)
}

#[test]
fn publish_updates_only_archive_entries() -> Result<()> {
    let source = release_files()?;
    let parent = tempfile::tempdir()?;
    let app = parent.path().join("my bin/termshare");
    fs::create_dir(source.path().join("ipc"))?;
    fs::write(source.path().join("private"), "ignore")?;
    archive::install(source.path(), &app)?;
    assert_eq!(fs::read_dir(&app)?.count(), 3 + DOCS.len());
    fs::write(app.join("local.txt"), "keep")?;
    for name in [EXE, SERIAL, NOTICES, "usage.md"] {
        fs::write(source.path().join(name), "updated")?;
    }
    archive::install(source.path(), &app)?;
    for name in [EXE, SERIAL, NOTICES, "usage.md"] {
        assert_eq!(fs::read_to_string(app.join(name))?, "updated");
    }
    assert_eq!(fs::read_to_string(app.join("local.txt"))?, "keep");
    assert_eq!(fs::read_dir(&app)?.count(), 4 + DOCS.len());
    Ok(())
}

#[test]
fn blocked_install_preserves_the_existing_release_and_cleans_staging() -> Result<()> {
    let source = release_files()?;
    let app = tempfile::tempdir()?;
    fs::write(app.path().join(EXE), "previous")?;
    fs::create_dir(app.path().join("usage.md"))?;
    assert!(archive::install(source.path(), app.path()).is_err());
    assert_eq!(fs::read_to_string(app.path().join(EXE))?, "previous");
    assert_eq!(fs::read_dir(app.path())?.count(), 2);
    Ok(())
}

#[cfg(unix)]
#[test]
fn publish_rejects_a_symlinked_installation_directory() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let app = parent.path().join("termshare");
    let other = tempfile::tempdir()?;
    std::os::unix::fs::symlink(other.path(), &app)?;
    let source = release_files()?;
    assert!(archive::install(source.path(), &app).is_err());
    assert_eq!(fs::read_dir(other.path())?.count(), 0);
    Ok(())
}

#[test]
fn archive_has_only_install_files_at_the_root() -> Result<()> {
    let source = tempfile::tempdir()?;
    let install = tempfile::tempdir()?;
    let name = archive_name("termshare v1/2+test", "host");
    assert_eq!(
        name,
        format!("termshare-v1-2+test-host.{}", archive::EXTENSION)
    );
    let path = source.path().join(name);
    let files = [
        EXE,
        SERIAL,
        NOTICES,
        "usage.md",
        "codex.toml",
        "troubleshooting.md",
        "release-checks.md",
    ];
    for file in files {
        fs::write(source.path().join(file), file)?;
    }
    fs::write(source.path().join("unrelated"), "do not ship")?;
    archive::pack(source.path(), &path)?;
    archive::extract(&path, install.path())?;
    assert_eq!(fs::read_dir(install.path())?.count(), files.len());
    for name in files {
        let file = install.path().join(name);
        assert_eq!(fs::read_to_string(&file)?, name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                file.metadata()?.permissions().mode() & 0o111 != 0,
                matches!(name, EXE | SERIAL)
            );
        }
    }
    Ok(())
}

#[test]
fn notices_require_text_only_for_compiled_external_packages() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let package = || Package {
        id: "dependency".into(),
        name: "dependency".into(),
        version: "1.2.3".into(),
        manifest_path: dir.path().join("Cargo.toml"),
        license: None,
        license_file: None,
    };
    let metadata = |pkg| Metadata {
        workspace_members: BTreeSet::from(["local".into()]),
        packages: vec![
            pkg,
            Package {
                id: "unused".into(),
                name: "unused".into(),
                ..package()
            },
        ],
    };
    let ids = BTreeSet::from(["local".into(), "dependency".into()]);
    assert!(notices(metadata(package()), &ids).is_err());
    fs::write(dir.path().join("terms.txt"), "Declared terms")?;
    fs::write(dir.path().join("NOTICE"), "Extra notice")?;
    let text = notices(
        metadata(Package {
            license_file: Some("terms.txt".into()),
            ..package()
        }),
        &ids,
    )?;
    assert!(text.contains("dependency 1.2.3"));
    assert!(text.contains("Copyright (c) 2019 Dave Hylands"));
    assert!(text.contains("Declared terms") && text.contains("Extra notice"));
    assert!(!text.contains("unused"));
    Ok(())
}
