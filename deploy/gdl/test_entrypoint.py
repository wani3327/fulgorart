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
        self.assertEqual(entrypoint.pixiv_args(self.path, {}), [
            "--download-archive", "/state/pixiv.arc", "-A", "20",
            "--write-metadata", "-D", "/staging", "--", self.url,
        ])

    def test_settings_and_overrides(self):
        self.path.write_text(self.settings + 'archive = "a b.arc"\nabort_after = 4')
        args = entrypoint.pixiv_args(self.path, {})
        self.assertEqual(args[1:4], ["/state/a b.arc", "-A", "4"])
        env = dict(PIXIV_BOOKMARKS_URL=self.url + "3", GDL_ARCHIVE="test.arc", GDL_ABORT_AFTER="7")
        args = entrypoint.pixiv_args(self.path, env)
        self.assertEqual(args[1:4], ["/state/test.arc", "-A", "7"])
        self.assertEqual(args[-1], self.url + "3")

    def test_gallery_dl_receives_raw_abort_value(self):
        self.path.write_text(self.settings + "abort_after = 0")
        self.assertEqual(entrypoint.pixiv_args(self.path, {})[3], "0")

    def test_bad_settings(self):
        for text in ["", "[broken", self.settings + 'archive = "../other"']:
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.path.write_text(text)
                entrypoint.pixiv_args(self.path, {})

    @patch("entrypoint.os.execvp")
    def test_passthrough(self, execute):
        entrypoint.main(["--version"])
        execute.assert_called_once_with("gallery-dl", ["gallery-dl", "--version"])
