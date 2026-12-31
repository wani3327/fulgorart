"""Exercise a password-protected, entirely local PC library without R2."""
import base64
from contextlib import closing
import html
from http.client import HTTPConnection
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

from distributed import png


def smoke(binaries, root):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    config = root / "config.toml"
    config.write_text(f"""[database]
path = "data/test.db"
[storage]
backend = "local"
path = "data/files"
[web]
port = {port}
""")
    env = dict(PATH=os.environ["PATH"], FULGORART_CONFIG_DIR=str(root),
               FULGORART_WEB_PASSWORD="test")
    source = root / "image.png"
    source.write_bytes(png(7))

    def run():
        return subprocess.run([binaries / "fulgorart-cli", "import", "local", source],
                              env=env, cwd=root, capture_output=True, text=True)

    assert "uploaded=1" in run().stdout
    assert "duplicates=1" in run().stdout
    original, = root.glob("data/files/**/original")
    thumbnail = original.with_name("thumbnail")
    assert thumbnail.read_bytes()[8:12] == b"WEBP"
    carousel = original.with_name("carousel")
    assert carousel.read_bytes()[8:12] == b"WEBP"
    assert original.read_bytes() == source.read_bytes()
    server = subprocess.Popen([binaries / "fulgorart-web"], env=env, cwd=root)

    def request(method, path, status, body=None, auth=True, **headers):
        if auth:
            headers["Authorization"] = "Basic " + base64.b64encode(b"test:test").decode()
        with closing(HTTPConnection("127.0.0.1", port, timeout=10)) as conn:
            conn.request(method, path, body, headers)
            response = conn.getresponse()
            data = response.read()
            assert response.status == status, (path, response.status, data[:200])
            return data

    try:
        for _ in range(100):
            try:
                request("GET", "/media/1/original", 401, auth=False)
                break
            except ConnectionRefusedError:
                time.sleep(.1)
        else:
            raise AssertionError("Server did not start")
        page = html.unescape(request("GET", "/", 200).decode())
        assert "/media/1/thumbnail" in page, [line for line in page.splitlines() if "src=" in line]
        assert request("GET", "/media/1/carousel", 200) == carousel.read_bytes()
        assert request("GET", "/media/1/thumbnail", 200) == thumbnail.read_bytes()
        assert request("GET", "/media/1/original", 206, Range="bytes=1-4") == png(7)[1:5]
        request("GET", "/media/1/unknown", 404)
        request("DELETE", "/api/images/1", 204)
        request("DELETE", "/api/trash", 204, "[1]", **{"Content-Type": "application/json"})
        assert not original.exists() and not thumbnail.exists() and not carousel.exists()
        assert source.exists()
    finally:
        server.terminate()
        server.wait(timeout=10)
    config.write_text(config.read_text().replace("data/files", "data/wrong"))
    assert run().returncode != 0


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        smoke(Path(sys.argv[1]).resolve(), Path(tmp))
