use std::{fs, path::Path, process::Command};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fulgorart-cli"));
    cmd.env_clear().current_dir(dir);
    cmd
}

#[test]
fn pipeline_uses_toml_with_env_overrides_and_keeps_secrets_private() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("config");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("secrets.env"), "FULGORART_WEB_PASSWORD=private").unwrap();
    fs::write(
        dir.join("config.toml"),
        r#"
        [ingest.pixiv]
        bookmarks_url = "https://example.invalid/bookmarks?x=1&y=2"
        archive = "my archive.arc"
        abort_after = 42
    "#,
    )
    .unwrap();
    let out = cli(tmp.path())
        .arg("pixiv-config")
        .env("GDL_ABORT_AFTER", "7")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"https://example.invalid/bookmarks?x=1&y=2\nmy archive.arc\n7\n"
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));

    fs::write(dir.join("secrets.env"), "bad line private").unwrap();
    let out = cli(tmp.path()).arg("pixiv-config").output().unwrap();
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));
}

#[test]
fn example_loads_and_invalid_settings_stop_before_import() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    let check = || {
        cli(tmp.path())
            .env("FULGORART_CONFIG_DIR", tmp.path())
            .arg("--help")
            .output()
            .unwrap()
    };
    assert!(!check().status.success());
    fs::write(
        &path,
        include_str!("../../../deploy/config.example/config.toml"),
    )
    .unwrap();
    assert!(check().status.success());
    for invalid in [
        "[ingest]\nconcurrency = 0",
        "[tagger]\ngeneral_threshold = 1.2",
        "[web]\nprot = 80",
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(!check().status.success());
    }
}

#[test]
fn legacy_dotenv_still_works_and_archive_cannot_escape_state() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join(".env"),
        "PIXIV_BOOKMARKS_URL=https://example.invalid/bookmarks",
    )
    .unwrap();
    let out = cli(tmp.path()).arg("pixiv-config").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"https://example.invalid/bookmarks\npixiv.arc\n20\n"
    );
    let out = cli(tmp.path())
        .arg("pixiv-config")
        .env("GDL_ARCHIVE", "../outside")
        .output()
        .unwrap();
    assert!(!out.status.success());
}
