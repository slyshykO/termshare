use std::process::Command;

#[test]
fn both_version_flags_report_the_embedded_build_version() {
    let expected = concat!("termshare ", env!("GIT_VERSION"));
    for flag in ["-V", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_termshare"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            expected
        );
    }
}
