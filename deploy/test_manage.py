import base64
import hashlib
import io
from contextlib import redirect_stdout
from pathlib import Path
import os
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest.mock import Mock

if __package__:
    from .audit import audit
else:
    from audit import audit


class AuditTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE image_asset(id, s3_key_base, file_size, sha256, deleted_at, upload_expires_at);
            INSERT INTO image_asset VALUES (2,'trash',0,'',1,NULL),(3,'pending',0,'',NULL,0);
        """)
        self.digest = hashlib.sha256(b"abc").digest()
        self.db.execute("INSERT INTO image_asset VALUES (1,'r2://a',3,?,NULL,NULL)", (self.digest.hex(),))
        self.client = Mock()

    def check(self, status, output, full=False):
        buf = io.StringIO()
        with redirect_stdout(buf):
            self.assertEqual(audit(self.db, self.client, "bucket", full), status)
        self.assertIn(output, buf.getvalue())

    def test_head(self):
        self.client.head_object.side_effect = [
            dict(ContentLength=3, ChecksumSHA256=base64.b64encode(self.digest).decode()),
            dict(ContentLength=1),
        ]
        self.check(0, "originals_verified=1")
        self.assertEqual([c.kwargs["Key"] for c in self.client.head_object.call_args_list],
                         ["a/original", "a/thumbnail"])

    def test_size_only(self):
        self.client.head_object.return_value = dict(ContentLength=3)
        self.check(0, "size_only=1")

    def test_full(self):
        self.client.head_object.return_value = dict(ContentLength=1)
        for body, code, message in [(b"abc", 0, "originals_verified=1"),
                                    (b"xyz", 1, "hash_mismatch"), (b"ab", 1, "size_mismatch")]:
            self.client.get_object.return_value = dict(Body=io.BytesIO(body))
            self.check(code, message, full=True)

    def test_missing_and_access_errors(self):
        for code, status, label in [("404", 1, "missing"), ("403", 2, "error")]:
            exc = Exception()
            exc.response = {"Error": {"Code": code}}
            self.client.head_object.side_effect = [dict(ContentLength=3), exc]
            self.check(status, f"asset=1 object=thumbnail {label}")

    def test_empty_thumbnail(self):
        self.client.head_object.side_effect = [dict(ContentLength=3), dict(ContentLength=0)]
        self.check(1, "object=thumbnail empty")


class PullTests(unittest.TestCase):
    def test_update(self):
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            repo = root / "repo"
            source = repo / "deploy"
            source.mkdir(parents=True)
            for name in ("pull-scripts.sh", "audit.py", "compose.yaml", "ingest-pixiv.sh"):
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
            self.assertEqual((root / "audit.py").read_bytes(), (source / "audit.py").read_bytes())
            before = compose.read_text()
            (source / "compose.yaml").write_text(before + "# updated\n")
            git("commit", "-am", "update")
            pull(validation=2, status=2)
            self.assertEqual(compose.read_text(), before)
            pull()
            self.assertEqual(compose.read_bytes(), (source / "compose.yaml").read_bytes())
            self.assertEqual(override.read_text(), "private")
            self.assertFalse(list(root.glob(".scripts.*")))
