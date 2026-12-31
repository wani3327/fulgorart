"""Black-box worker smoke test. Build web and full CLI first.

Run python3 tests/distributed.py [target/debug]. Set ORT_DYLIB_PATH to
exercise predictions using a small deterministic ONNX model as well.
Set REMOTE_CLI to a separate import,tag,remote binary to test backend defaults.
Set BENCH_IMPORT=1 with release binaries, GNU time and FFmpeg to report RSS.
"""
import base64
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
import zlib


class Objects(BaseHTTPRequestHandler):
    """Local object store with checksum checking for both transfer paths."""
    def log_message(self, *args):
        pass  # Never log signed URLs.

    @property
    def key(self):
        return urlsplit(self.path).path

    def do_PUT(self):
        data = self.rfile.read(int(self.headers["Content-Length"]))
        digest = base64.b64encode(hashlib.sha256(data).digest()).decode()
        checksum = self.headers.get("x-amz-checksum-sha256")
        if self.key.endswith("/original") and (digest != checksum or self.server.reject):
            self.send_error(400)
            return
        self.server.writes.append(self.key)
        self.server.objects[self.key] = data
        self.send_response(200)
        self.end_headers()

    def do_HEAD(self):
        data = self.server.objects.get(self.key)
        if data is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("x-amz-checksum-sha256",
                         base64.b64encode(hashlib.sha256(data).digest()).decode())
        self.end_headers()
        if self.command == "GET":
            self.wfile.write(data)

    do_GET = do_HEAD


def png(color):
    def chunk(name, data):
        return (struct.pack(">I", len(data)) + name + data +
                struct.pack(">I", zlib.crc32(name + data)))

    return (b"\x89PNG\r\n\x1a\n" +
            chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 2, 8, 2, 0, 0, 0)) +
            chunk(b"IDAT", zlib.compress((b"\0" + bytes([color])*6)*2)) +
            chunk(b"IEND", b""))


def run_test(bin_dir, root, store):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    endpoint = f"http://127.0.0.1:{store.server_port}"
    env = dict(RUST_LOG="trace", PATH=os.environ["PATH"], HOME=str(root), FULGORART_DB_PATH=str(root/"gallery.db"),
               FULGORART_WEB_PORT=str(port), FULGORART_WEB_PASSWORD="browser",
               FULGORART_WORKER_TOKEN="test-worker", FULGORART_R2_ENDPOINT=endpoint,
               FULGORART_R2_ACCESS_KEY_ID="id", FULGORART_R2_SECRET_ACCESS_KEY="secret",
               FULGORART_R2_BUCKET="bucket")
    remote = dict(FULGORART_DB_BACKEND="remote", FULGORART_DB_PATH=str(root/"unused.db"),
                  FULGORART_DB_ENDPOINT=f"http://127.0.0.1:{port}")

    def cli(*args, local=False, success=True, extra=None, measure=False):
        settings = env.copy()
        binary = bin_dir/"fulgorart-cli"
        if not local:
            settings.update(remote)
            if os.getenv("REMOTE_CLI"):
                binary = Path(os.environ["REMOTE_CLI"]).resolve()
                del settings["FULGORART_DB_BACKEND"]  # remote-only default
            for key in list(settings):
                if key.startswith("FULGORART_R2"):
                    del settings[key]
        command = [binary, *args]
        if measure:
            command = ["/usr/bin/time", "-f", "%M", "-o", "rss", *command]
        result = subprocess.run(command, cwd=root, timeout=120,
                                capture_output=True, text=True, env=settings | (extra or {}))
        assert "X-Amz-Signature" not in result.stderr and "test-worker" not in result.stderr
        if success is not None:
            assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
        if measure:
            rss = int((root/"rss").read_text()) / 1024
            backend = "sqlite" if local else "remote"
            print(f"{backend} {args[-1].name} {rss:.1f} MiB")
        return result

    log = root/"server.log"
    with log.open("w") as file:
        web = subprocess.Popen([bin_dir/"fulgorart-web"], cwd=root, env=env, stdout=file, stderr=file)
    try:
        for _ in range(200):
            assert web.poll() is None
            try:
                with socket.create_connection(("127.0.0.1", port)):
                    break
            except OSError:
                time.sleep(.05)
        cli("tag")  # Empty queue without model files.
        cli("tag", extra={"FULGORART_WORKER_TOKEN": "wrong"}, success=False)
        with sqlite3.connect(env["FULGORART_DB_PATH"]) as db:
            def rows(sql):
                return db.execute(sql).fetchall()

            image = root/"image.png"
            image.write_bytes(png(200))
            with concurrent.futures.ThreadPoolExecutor(2) as pool:
                attempts = list(pool.map(lambda local: cli("import", "local", image, "--source-type", "x",
                                                           local=local, success=None), [True, False]))
            assert any(r.returncode == 0 for r in attempts), [r.stderr for r in attempts]
            assert all(r.returncode == 0 or "retry later" in r.stderr for r in attempts)
            cli("import", "local", image, "--source-type", "pixiv")
            assert sorted(Path(k).name for k in store.writes) == ["carousel", "original", "thumbnail"]
            assert rows("SELECT source_type FROM post JOIN image_asset ON post.id=post_id") == [("pixiv",)]
            assert rows("SELECT status FROM tag_job") == [("uploaded",)]

            image.write_bytes(png(10))
            store.reject = True
            cli("import", "local", image, success=False)
            assert image.exists()
            store.reject = False
            cli("import", "local", image)
            image.write_bytes(png(100))
            cli("import", "local", image, local=True)
            # Three completed images and two previews from the rejected remote upload.
            assert len(set(store.writes)) == len(store.writes) == 11
            assert rows("SELECT count(*) FROM tag_job WHERE status='uploaded'") == [(3,)]
            assert not (root/"unused.db").exists()

            if os.getenv("ORT_DYLIB_PATH"):
                model = deterministic_model(root)
                key = next(k for k in store.objects if k.endswith("/original"))
                outputs = cli("tag", "--input", image, "--input", endpoint+key,
                              "--input", "r2://"+key.removeprefix("/bucket/"),
                              local=True, extra=model | {"FULGORART_DB_BACKEND":"remote"})
                lines = [json.loads(line) for line in outputs.stdout.splitlines()]
                assert len(lines) == 3 and all(len(line["tags"]) == 5 for line in lines)
                assert rows("SELECT DISTINCT status FROM tag_job") == [("uploaded",)]
                cli("tag", "--batch-size", "1", "--max-batches", "1", extra=model)
                assert rows("SELECT count(*) FROM tag_job WHERE status='tagged'") == [(1,)]
                cli("tag", local=True, extra=model)
                assert rows("SELECT DISTINCT status FROM tag_job") == [("tagged",)]
                assert rows("SELECT name,count(*) FROM image_tag JOIN tag ON tag.id=tag_id "
                            "GROUP BY name ORDER BY name") == [("safe", 3), ("sky", 3)]
        if os.getenv("BENCH_IMPORT"):
            for local in (True, False):
                # Use distinct bytes for the two runs against the same gallery.
                benchmark(root, cli, local)
    finally:
        web.terminate()
        web.wait(timeout=10)
        assert "X-Amz-Signature" not in log.read_text() and "test-worker" not in log.read_text()


def benchmark(root, cli, local):
    media = root/("local" if local else "remote")
    (media/"four").mkdir(parents=True)
    cases = ["test.png", "test.jpg", "video.mp4", *(f"four/{i}.jpg" for i in range(4))]
    for i, name in enumerate(cases):
        path = media/name
        video = name.endswith(".mp4")
        source = "3840x2160:rate=12:duration=3" if video else "6000x4000:rate=1:duration=1"
        options = ["-c:v", "mpeg4"] if video else ["-frames:v", "1", "-q:v", str(i+2)]
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size="+source,
                        "-vf", "hflip" if local else "null", *options, path], check=True)
        if name.startswith("four/"):
            Path(str(path)+".json").write_text(json.dumps({"category": "pixiv", "id": i}))
        else:
            result = cli("import", "local", path, local=local, measure=True)
            assert "uploaded=1 " in result.stdout
    result = cli("import", "gallery-dl", "--concurrency", "4", media/"four",
                 local=local, measure=True)
    assert "uploaded=4 " in result.stdout


def deterministic_model(root):
    # Minimal ONNX GraphProto with WD14 input shape and a fixed score initializer.
    def varint(n):
        return bytes([n]) if n < 128 else bytes([128 | n & 127]) + varint(n >> 7)

    def field(index, value):
        if isinstance(value, int):
            return varint(index*8) + varint(value)
        return varint(index*8+2) + varint(len(value)) + value

    def tensor(name, dims):
        shape = b"".join(field(1, field(1, d)) for d in dims)
        return field(1, name) + field(2, field(1, field(1, 1) + field(2, shape)))

    scores = struct.pack("<6f", .95, .3, .2, .1, .8, .5)
    constants = field(1, 1)+field(1, 6)+field(2, 1)+field(8, b"out")+field(9, scores)
    graph = (field(2, b"test")+field(5, constants)+field(11, tensor(b"in", [1, 448, 448, 3]))+
             field(12, tensor(b"out", [1, 6])))
    (root/"test.onnx").write_bytes(field(1, 8)+field(7, graph)+field(8, field(2, 13)))
    (root/"labels.csv").write_text("tag_id,name,category\n1,safe,9\n2,b,9\n3,c,9\n4,d,9\n5,sky,0\n6,person,4\n")
    return dict(ORT_DYLIB_PATH=os.environ["ORT_DYLIB_PATH"], WD14_MODEL_PATH="test.onnx",
                WD14_LABELS_PATH="labels.csv")


if __name__ == "__main__":
    binaries = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug").resolve()
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Objects) as server:
        server.objects, server.writes, server.reject = {}, [], False
        threading.Thread(target=server.serve_forever, daemon=True).start()
        run_test(binaries, Path(tmp), server)
        server.shutdown()
