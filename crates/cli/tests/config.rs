use std::{fs, path::Path, process::Command};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fulgorart-cli"));
    cmd.env_clear().current_dir(dir);
    cmd
}

#[test]
#[cfg(feature = "import")]
fn pipeline_ignores_env_overrides_and_keeps_secrets_private() {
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
    assert!(help.contains("default: 2"));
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
        "[logging]\nlevel = 'nonsense!'",
        "[logging]\nmax_size_mib = 0",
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("default: 3"));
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
        "[database]\npath = 'test.db'\n[storage]\nendpoint = 'http://127.0.0.1:1'\n[ingest]\ndecode_memory_mib = 1",
    )
    .unwrap();
    let out = cli(tmp.path())
        .env("FULGORART_CONFIG_DIR", tmp.path())
        .env("FULGORART_DB_PATH", "ignored.db")
        .env("FULGORART_R2_ENDPOINT", "http://127.0.0.1:1")
        .args(["import", "gallery-dl", "--remove-imported", "stage"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("rejected=1 failed=0"));
    assert!(file.exists() && sidecar.exists());
    let log = fs::read_to_string(tmp.path().join("logs/fulgorart.log")).unwrap();
    assert!(log.contains("[import]") && log.contains("rejected=1 failed=0"));
    assert!(tmp.path().join("tmp").is_dir());
    assert!(tmp.path().join("locks/log.lock").exists());
    assert!(db_path.exists());
    assert!(!tmp.path().join("ignored.db").exists());
    let db = fulgorart_db::Db::connect(&db_path).await.unwrap();
    assert!(db.get_post_by_source("pixiv", "1").await.unwrap().is_none());
    assert!(db.list_image_assets(1, 10).await.unwrap().is_empty());
}

#[test]
fn worker_log_is_rejected_before_logging_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let result = cli(tmp.path()).arg("worker-log").output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!tmp.path().join("logs").exists());
}

#[test]
#[cfg(all(feature = "import", feature = "sqlite"))]
fn workers_share_rotated_logs_and_keep_console_output() {
    use std::process::Stdio;
    use std::time::{Duration, SystemTime};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = root.join("config.toml");
    fs::write(&config, "[database]\npath='data/site.db'\n[logging]\nlevel='info'\nmax_size_mib=1\nretention_days=2").unwrap();
    let logs = root.join("data/logs");
    fs::create_dir_all(&logs).unwrap();
    let active = logs.join("fulgorart.log");
    fs::File::create(&active)
        .unwrap()
        .set_len(1024 * 1024)
        .unwrap();
    let old_archive = logs.join("fulgorart-20200101T010203123456789.log");
    let unrelated = logs.join("fulgorart-personal.log");
    for path in [&old_archive, &unrelated] {
        fs::File::create(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(86400 * 3))
            .unwrap();
    }

    fs::create_dir(root.join("stage")).unwrap();
    let start = |dir: &Path| {
        cli(root)
            .env("FULGORART_CONFIG_DIR", dir)
            .env("RUST_LOG", "off")
            .args(["import", "gallery-dl", "stage"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(
        other.join("config.toml"),
        "[database]\npath='data/other.db'\n[logging]\nmax_size_mib=1",
    )
    .unwrap();
    for child in [start(root), start(&other)] {
        assert!(child.wait_with_output().unwrap().status.success());
    }
    let contents = fs::read_to_string(&active).unwrap();
    assert_eq!(
        contents
            .matches("CLI started command=\"import gallery-dl\"")
            .count(),
        2
    );
    assert!(contents
        .lines()
        .filter(|line| line.contains("CLI started"))
        .all(|line| !line.contains("stage")));
    assert_eq!(contents.matches("uploaded=0 duplicates=0").count(), 2);
    assert!(unrelated.exists() && old_archive.exists());
    assert_eq!(fs::read_dir(&logs).unwrap().count(), 4);

    fs::write(
        config,
        "[database]\npath='data/site.db'\n[logging]\nlevel='warn'",
    )
    .unwrap();
    let out = start(root).wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("uploaded=0 duplicates=0"));
    assert_eq!(fs::read_to_string(active).unwrap(), contents);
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
