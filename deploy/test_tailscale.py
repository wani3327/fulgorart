"""Offline checks for the remote tagger entrypoint with fake processes."""
from pathlib import Path
import os
import subprocess
import tempfile
import time
import unittest

ENTRYPOINT = Path(__file__).resolve().parents[1] / "crates/cli/tailscale-entrypoint.sh"
STUB = """#!/usr/bin/env python3
import os, signal, socket, sys
from pathlib import Path
app = Path(sys.argv[0]).name
env = os.environ
if app != "fulgorart-cli":
    assert "FULGORART_WORKER_TOKEN" not in env
if app == "tailscaled":
    assert "--state=mem:" in sys.argv and "--tun=userspace-networking" in sys.argv
    assert "--socks5-server=127.0.0.1:1055" in sys.argv
    sock = socket.socket(socket.AF_UNIX)
    path = next(arg.split("=",1)[1] for arg in sys.argv if arg.startswith("--socket="))
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    sock.bind(path)
    try:
        signal.pause()
    finally:
        Path("stopped").touch()
elif app == "tailscale":
    if "up" in sys.argv:
        assert "--auth-key=file:/run/secrets/auth" in sys.argv
        assert "--advertise-tags=tag:fulgorart-worker" in sys.argv
        Path("connected").touch()
    else:
        assert Path("connected").exists()
        print('{"BackendState":"Running"}' if not env.get("OFFLINE") else '{}')
else:
    assert Path("connected").exists()
    assert env["FULGORART_WORKER_PROXY"] == "socks5h://127.0.0.1:1055"
    assert env["FULGORART_DB_BACKEND"] == "remote"
    assert env["FULGORART_WORKER_TOKEN"] == "private"
    assert "ALL_PROXY" not in env and "HTTPS_PROXY" not in env
    assert sys.argv[1:] == ["tag", "--max-batches", "5"]
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    Path("started").touch()
    if env.get("WAIT"):
        try:
            signal.pause()
        finally:
            Path("cancelled").touch()
    sys.exit(int(env.get("STATUS", 0)))
"""


class Entrypoint(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)
        for app in ("tailscaled", "tailscale", "fulgorart-cli"):
            path = self.work / app
            path.write_text(STUB)
            path.chmod(0o755)

    def start(self, **options):
        return subprocess.Popen(
            [ENTRYPOINT, "tag", "--max-batches", "5"],
            cwd=self.work,
            env=dict(PATH=f"{self.work}:{os.environ['PATH']}", TMPDIR=str(self.work),
                     FULGORART_WORKER_TOKEN="private", TS_AUTHKEY_FILE="/run/secrets/auth",
                     FULGORART_DB_ENDPOINT="https://host.example.ts.net", **options),
        )

    def test_empty_queue_and_failure_exit_codes(self):
        for status in (0, 17):
            with self.start(STATUS=str(status)) as job:
                self.assertEqual(job.wait(timeout=10), status)
            for marker in ("started", "stopped", "connected"):
                (self.work / marker).unlink()

    def test_no_work_before_ready(self):
        with self.start(OFFLINE="1") as job:
            self.assertEqual(job.wait(timeout=10), 1)
        self.assertFalse((self.work / "started").exists())
        self.assertTrue((self.work / "stopped").exists())

    def test_forwards_shutdown(self):
        with self.start(WAIT="1") as job:
            for _ in range(100):
                if (self.work / "started").exists():
                    break
                time.sleep(.05)
            job.terminate()
            self.assertEqual(job.wait(timeout=10), 143)
        for marker in ("cancelled", "stopped"):
            self.assertTrue((self.work / marker).exists())


if __name__ == "__main__":
    unittest.main()
