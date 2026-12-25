use std::{fs, path::Path, process::Command};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fulgorart-cli"));
    cmd.env_clear().current_dir(dir);
    cmd
}

#[test]
#[cfg(feature = "import")]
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
        decode_memory_mib = 64
    "#,
    )
    .unwrap();
    let out = cli(tmp.path())
        .args(["import", "gallery-dl", "--help"])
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
        "[ingest]\ndecode_memory_mib = 0",
        "[tagger]\ngeneral_threshold = 1.2",
        "[web]\nprot = 80",
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(!check().status.success());
    }
}

#[test]
#[cfg(feature = "import")]
fn legacy_dotenv_still_works() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(".env"), "GDL_CONCURRENCY=3").unwrap();
    let out = cli(tmp.path())
        .args(["import", "gallery-dl", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("GDL_CONCURRENCY=3"));
}

#[cfg(all(feature = "import", feature = "sqlite"))]
#[tokio::test]
async fn decode_budget_rejects_large_frames_before_claim_or_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let stage = tmp.path().join("stage");
    let db_path = tmp.path().join("test.db");
    fs::create_dir(&stage).unwrap();
    let file = stage.join("test.webp");
    let sidecar = stage.join("test.webp.json");
    image::RgbaImage::new(640, 480).save(&file).unwrap();
    fs::write(&sidecar, r#"{"category":"pixiv","id":1}"#).unwrap();
    fs::write(
        tmp.path().join("config.toml"),
        "[ingest]\ndecode_memory_mib = 1",
    )
    .unwrap();
    let out = cli(tmp.path())
        .env("FULGORART_CONFIG_DIR", tmp.path())
        .env("FULGORART_DB_PATH", &db_path)
        .env("FULGORART_R2_ENDPOINT", "http://127.0.0.1:1")
        .args(["import", "gallery-dl", "--remove-imported", "stage"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("rejected=1 failed=0"));
    assert!(file.exists() && sidecar.exists());
    let db = fulgorart_db::Db::connect(&db_path).await.unwrap();
    assert!(db.get_post_by_source("pixiv", "1").await.unwrap().is_none());
    assert!(db.list_image_assets(1, 10).await.unwrap().is_empty());
}

#[test]
fn legacy_cloud_settings_warn_without_disclosing_values() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("config");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        r#"
        [database]
        backend = "remote"
        endpoint = "https://worker.example"
        [tagger.cloud_run]
        project_id = "private"
    "#,
    )
    .unwrap();
    let out = cli(tmp.path()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let warning = String::from_utf8_lossy(&out.stderr);
    assert!(warning.contains("deprecated") && !warning.contains("private"));
}
