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
        [ingest]
        concurrency = 2
    "#,
    )
    .unwrap();
    let out = cli(tmp.path())
        .args(["gallery-dl", "--help"])
        .env("GDL_CONCURRENCY", "7")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("GDL_CONCURRENCY=7"));
    assert!(!help.contains("private"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));

    fs::write(dir.join("secrets.env"), "bad line private").unwrap();
    let out = cli(tmp.path()).arg("--help").output().unwrap();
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
fn legacy_dotenv_still_works() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(".env"), "GDL_CONCURRENCY=3").unwrap();
    let out = cli(tmp.path())
        .args(["gallery-dl", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("GDL_CONCURRENCY=3"));
}
