import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class PullTests(unittest.TestCase):
    def test_update(self):
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            repo = root / "repo"
            source = repo / "deploy"
            source.mkdir(parents=True)
            for name in ("pull-scripts.sh", "compose.yaml", "ingest-pixiv.sh"):
                shutil.copy(Path(__file__).with_name(name), source)
            script = shutil.copy(source / "pull-scripts.sh", root)
            (root / "docker").write_text('#!/bin/sh\nexit "$VALIDATION"\n')
            (root / "docker").chmod(0o700)
            env = dict(PATH=f"{root}:{os.defpath}", HOME=path, FULGORART_REPO=repo.as_uri())

            def git(*args):
                subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=test@example.org",
                                *args], cwd=repo, env=env, check=True, capture_output=True)

            def pull(*args, status=0, validation=0):
                result = subprocess.run([script, *args], env=dict(env, VALIDATION=str(validation)),
                                        capture_output=True)
                self.assertEqual(result.returncode, status, result.stderr)

            git("init", "-b", "main")
            git("add", "deploy")
            git("commit", "-m", "initial")
            compose = root / "compose.yaml"
            compose.write_text("local")
            override = root / "compose.override.yaml"
            override.write_text("private")
            pull(status=1)
            self.assertEqual(compose.read_text(), "local")
            pull("--replace-compose")
            self.assertEqual((root / "ingest-pixiv.sh").read_bytes(), (source / "ingest-pixiv.sh").read_bytes())
            before = compose.read_text()
            (source / "compose.yaml").write_text(before + "# updated\n")
            git("commit", "-am", "update")
            pull(validation=2, status=2)
            self.assertEqual(compose.read_text(), before)
            pull()
            self.assertEqual(compose.read_bytes(), (source / "compose.yaml").read_bytes())
            self.assertEqual(override.read_text(), "private")
            self.assertFalse(list(root.glob(".scripts.*")))
