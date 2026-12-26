import io
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import entrypoint


class DownloaderTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "config.toml"
        self.url = "https://example.invalid/bookmarks?x=1&y=2"
        self.settings = f'[ingest.pixiv]\nbookmarks_url = "{self.url}"\n'

    def test_defaults(self):
        self.path.write_text(self.settings)
        self.assertEqual(entrypoint.pixiv_command(self.path)[0], [
            "--download-archive", "/state/pixiv.arc", "-A", "20",
            "--write-metadata", "-D", "/staging", "--", self.url,
        ])

    def test_settings_ignore_environment(self):
        self.path.write_text(self.settings + 'archive = "a b.arc"\nabort_after = 4')
        args = entrypoint.pixiv_command(self.path)[0]
        self.assertEqual(args[1:4], ["/state/a b.arc", "-A", "4"])
        env = dict(PIXIV_BOOKMARKS_URL=self.url + "3", GDL_ARCHIVE="test.arc", GDL_ABORT_AFTER="7")
        with patch.dict("os.environ", env):
            self.assertEqual(entrypoint.pixiv_command(self.path)[0], args)

    def test_gallery_dl_receives_raw_abort_value(self):
        self.path.write_text(self.settings + "abort_after = 0")
        self.assertEqual(entrypoint.pixiv_command(self.path)[0][3], "0")

    def test_bad_settings(self):
        for text in ["", "[broken", self.settings + 'archive = "../other"']:
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.path.write_text(text)
                entrypoint.pixiv_command(self.path)[0]

    @patch("entrypoint.os.execvp")
    def test_passthrough(self, execute):
        entrypoint.main(["--version"])
        execute.assert_called_once_with("gallery-dl", ["gallery-dl", "--version"])

    def test_log_config(self):
        for settings, expected in [("", 50 << 20), ("max_size_mib = 2", 2 << 20),
                                   ('level = "off"', 0)]:
            self.path.write_text(self.settings + "[logging]\n" + settings)
            self.assertEqual(entrypoint.pixiv_command(self.path)[1], expected)

    def test_download_output_and_exit_status(self):
        log = self.path.parent / "logs/gallery-dl.log"
        command = [sys.executable, "-c", "import sys; print('file'); sys.exit('failed')"]
        with patch("entrypoint.sys.stdout", io.TextIOWrapper(io.BytesIO())) as console:
            self.assertEqual(entrypoint.run_logged(command, log, 1024), 1)
            self.assertEqual(console.buffer.getvalue(), b"file\nfailed\n")
        self.assertEqual(log.read_bytes(), b"file\nfailed\n")

    def test_rotation_keeps_archives(self):
        log = self.path.parent / "gallery-dl.log"
        log.write_bytes(b"old")
        os.utime(log, (0, 0))
        for chunk in [b"a", b"b", b"c"]:
            entrypoint.append_log(log, chunk, 2)
        self.assertEqual(log.read_bytes(), b"c")
        archives = log.parent.glob("gallery-dl-*.log")
        self.assertCountEqual([p.read_bytes() for p in archives], [b"old", b"ab"])
