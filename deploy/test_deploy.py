"""Offline deployment checks using temporary credentials and a fake Docker CLI."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest


DEPLOY = Path(__file__).resolve().parent


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(HOME=tmp.name, TMPDIR=tmp.name, PATH=f"{tmp.name}:{os.defpath}")

    def test_migrate_only_active_settings(self):
        gallery = self.root / ".config/gallery-dl/config.json"
        gallery.parent.mkdir(parents=True)
        gallery.write_bytes(b'{"token":"keep"}')
        old = self.root / ".env"
        old.write_text(
            "FULGORART_DB_PATH=/data/library.db\n"
            "FULGORART_WORKER_TOKEN=private\n"
            "TAGGER_BATCH_SIZE=12\n"
            "FULGORART_GCP_PROJECT_ID=obsolete\n"
        )
        (self.root / "ingest.env").write_text(
            "FULGORART_REMOTE_BATCH_SIZE=150\n"
            "FULGORART_CLOUD_RUN_JOB_NAME=obsolete\n"
            "GDL_ARCHIVE=existing.arc\n"
        )
        cmd = [sys.executable, DEPLOY / "migrate-config.py"]
        subprocess.run(cmd, cwd=self.root, env=self.env, check=True, capture_output=True)
        config = self.root / "config"
        settings = tomllib.loads((config / "config.toml").read_text())
        self.assertEqual(settings["tagger"], {"batch_size": 12})
        self.assertEqual(settings["database"]["path"], "/data/library.db")
        self.assertEqual(settings["ingest"]["pixiv"]["archive"], "existing.arc")
        self.assertEqual((config / "secrets.env").read_text(), "FULGORART_WORKER_TOKEN=private\n")
        self.assertEqual((config / "gallery-dl.json").read_bytes(), gallery.read_bytes())
        self.assertIn("obsolete", old.read_text())
        for file in config.iterdir():
            self.assertEqual(file.stat().st_mode & 0o077, 0)
        retry = subprocess.run(cmd, cwd=self.root, env=self.env, capture_output=True)
        self.assertNotEqual(retry.returncode, 0)

    def test_pipeline_exits_after_import_even_on_failure(self):
        script = shutil.copy(DEPLOY / "ingest-pixiv.sh", self.root)
        docker = self.root / "docker"
        docker.write_text(
            '#!/bin/sh\necho "$*" >> calls\n'
            'case "$*" in *"$FAIL_STEP"*) exit 1;; esac\n'
        )
        docker.chmod(0o700)
        for step in ("none", "gdl", "cli"):
            with self.subTest(step=step):
                log = self.root / "calls"
                log.write_text("")
                result = subprocess.run([script], cwd=self.root,
                                        env=self.env | {"FAIL_STEP": step}, capture_output=True)
                self.assertEqual(result.returncode, int(step != "none"))
                calls = log.read_text().splitlines()
                self.assertEqual(calls[-1], "compose run --rm -T cli import gallery-dl --remove-imported /staging")
                self.assertCountEqual(calls, [
                    "compose run --rm -T cli worker-log",
                    "compose run --rm -T gdl pixiv",
                    "compose run --rm -T cli import gallery-dl --remove-imported /staging",
                ])
