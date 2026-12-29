"""Offline deployment checks using a fake Docker CLI."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


DEPLOY = Path(__file__).resolve().parent


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(HOME=tmp.name, TMPDIR=tmp.name, PATH=f"{tmp.name}:{os.defpath}")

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
                self.assertEqual(calls, [
                    "compose run --rm -T gdl pixiv",
                    "compose run --rm -T cli import gallery-dl --remove-imported /staging",
                ])
