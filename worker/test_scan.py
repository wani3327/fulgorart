from pathlib import Path
import sqlite3
import unittest
from unittest.mock import Mock

import numpy as np
from PIL import Image

from models import CCIPIndex, ccip_input, pixai_input, pixai_tags
from scan import Scan, load_aliases, metadata_tags, secure


class TestWorker(unittest.TestCase):
    def test_metadata(self):
        aliases = load_aliases(Path(__file__).with_name("aliases.example.json"))
        tags = ["#Ｍisono  Mika", "聖園ミカ", "unrelated"]
        self.assertEqual(metadata_tags(tags, aliases),
                         [dict(category="character", name="misono_mika_(blue_archive)")])

    def test_transport(self):
        for url in ["https://example.org", "http://localhost:3000"]:
            secure(url)
        for url in ["http://example.org", "file:///secret", "http://localhost.example.org"]:
            with self.assertRaises(ValueError):
                secure(url)

    def test_image_inputs(self):
        image = Image.new("RGB", (20, 10), "red")
        data = pixai_input(image)
        self.assertEqual(data.shape, (1, 3, 1008, 1008))
        self.assertEqual(data.dtype, np.float32)
        np.testing.assert_array_equal(data[0, :, 0, 0], [-1, -1, -1])
        np.testing.assert_array_equal(data[0, :, 504, 504], [1, -1, -1])
        ccip = ccip_input(image)
        self.assertEqual(ccip.shape, (1, 3, 384, 384))
        np.testing.assert_allclose(ccip[0, 0, 0, 0], (1 - 0.48145466) / 0.26862954)

    def test_pixai_vocabulary(self):
        config = dict(tags=["cat", "solo", "mika", "rating:s"],
                      tags_split=[("general", 2), ("character", 1), ("rating", 1)],
                      category_best_threshold={"character": 0.27, "general": 0.17})
        scores = np.array([0.1, 0.18, 0.28, 0.99])
        results = pixai_tags(scores, config)
        self.assertEqual([r["name"] for r in results], ["mika", "solo"])
        with self.assertRaises(ValueError):
            pixai_tags(scores[:-1], config)

    def test_ccip_ranks_then_rejects_unknowns(self):
        index = CCIPIndex.__new__(CCIPIndex)
        index.threshold = 0.21
        index.metric = Mock()
        index.build([("a", np.array([0, 1])), ("b", np.array([1, 0]))])
        for distance, expected in [(0.15, ["b"]), (0.3, [])]:
            index.metric.run.return_value = [np.array([[0, distance], [distance, 0]])]
            self.assertEqual([p["name"] for p in index.match(np.array([1, 0]))], expected)

    def test_failed_upload_does_not_advance_checkpoint(self):
        gallery = Mock(url="https://gallery.test")
        row = dict(id=7, sha256="a", pixiv_tags=["Mika"])
        gallery.submit.side_effect = [RuntimeError("temporary failure"), None]
        with sqlite3.connect(":memory:") as cache:
            scan = Scan(gallery, cache, aliases={"mika": ("character", "mika")})
            with self.assertRaises(RuntimeError):
                scan.process(row)
            self.assertTrue(scan.process(row))
            self.assertFalse(scan.process(row))
            self.assertEqual(gallery.submit.call_count, 2)
            gallery.original.assert_not_called()

    def test_cached_rescan_and_reference_withdrawal(self):
        gallery = Mock(url="https://gallery.test")
        rows = [dict(id=1, sha256="a", reference="mika"),
                dict(id=2, sha256="b", reference=None)]
        gallery.images.side_effect = lambda references=False, **kw: (
            [row for row in rows if row["reference"]] if references else rows
        )
        index = CCIPIndex.__new__(CCIPIndex)
        index.encode = Mock(return_value=np.array([1, 0]))
        index.match = Mock(return_value=[dict(name="mika", category="character", score=0.9)])
        pixai = Mock()
        pixai.predict.return_value = [dict(name="solo", category="general", score=0.99)]
        with sqlite3.connect(":memory:") as cache:
            scan = Scan(gallery, cache, ccip=index, pixai=pixai)
            self.assertEqual(scan.run(), 0)
            self.assertEqual(gallery.submit.call_count, 3)
            gallery.submit.reset_mock()
            self.assertEqual(scan.run(), 0)
            gallery.submit.assert_not_called()
            rows[0]["reference"] = None
            self.assertEqual(scan.run(), 0)
            self.assertEqual(gallery.submit.call_count, 1)
            self.assertEqual(gallery.submit.call_args.args[-1], [])
            self.assertEqual(gallery.original.call_count, 3)  # reference first, then both PixAI inputs
            self.assertEqual(index.encode.call_count, 2)
            self.assertEqual(pixai.predict.call_count, 2)


if __name__ == "__main__":
    unittest.main()
