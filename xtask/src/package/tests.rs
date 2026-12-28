use super::*;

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
