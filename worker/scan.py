"""One bounded-memory pass over the gallery, run on the owner's desktop."""
import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import sqlite3
import sys
import unicodedata
from urllib.parse import urlsplit

import numpy as np
from PIL import Image
import requests

from models import CCIP, PIXAI, CCIPIndex, PixAI


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def normalize(text):
    text = unicodedata.normalize("NFKC", text).strip().lstrip("#").casefold()
    return "_".join(text.split())


def load_aliases(path):
    aliases = {}
    for category, entries in json.loads(path.read_text(encoding="utf-8")).items():
        if category not in ("general", "copyright", "character"):
            raise ValueError(f"Unknown category {category}")
        for name, variants in entries.items():
            if (not isinstance(variants, list) or not name or name.startswith("-")
                    or any(c.isspace() for c in name) or len(name.encode()) > 256):
                raise ValueError(f"Invalid alias entry for {name}")
            for variant in [name, *variants]:
                key = normalize(variant)
                if not key or aliases.setdefault(key, (category, name)) != (category, name):
                    raise ValueError(f"Empty or ambiguous alias {variant!r}")
    return aliases


def metadata_tags(tags, aliases):
    matches = {aliases[normalize(tag)] for tag in tags if normalize(tag) in aliases}
    return [dict(category=category, name=name) for category, name in sorted(matches)]


def secure(url):
    parts = urlsplit(url)
    if not (parts.scheme == "https" or
            (parts.scheme == "http" and parts.hostname in ("localhost", "127.0.0.1", "::1"))):
        raise ValueError("Use HTTPS or a loopback tunnel")


class Gallery:
    def __init__(self, url, password):
        secure(url)
        self.url = url.rstrip("/") + "/api/worker/images"
        self.api = requests.Session()
        credentials = base64.b64encode(f"worker:{password}".encode()).decode("ascii")
        self.api.headers["Authorization"] = f"Basic {credentials}"

    def request(self, method, suffix="", **kwargs):
        response = self.api.request(method, self.url + suffix, timeout=60,
                                    allow_redirects=False, **kwargs)
        if not 200 <= response.status_code < 300:
            raise RuntimeError(f"Gallery returned HTTP {response.status_code}")
        return response

    def images(self, references=False, metadata=False):
        after = 0
        while True:
            page = self.request("GET", params=dict(after=after, references=str(references).lower(),
                                                   metadata=str(metadata).lower())).json()
            if not page:
                return
            yield from page
            after = page[-1]["id"]

    def original(self, row):
        url = self.request("GET", f"/{row['id']}/original").json()
        secure(url)
        # Never forward the gallery's Basic credentials to storage.
        response = requests.get(url, timeout=90, allow_redirects=False)
        if response.status_code != 200:
            raise RuntimeError(f"Object storage returned HTTP {response.status_code}")
        if hashlib.sha256(response.content).hexdigest() != row["sha256"]:
            raise ValueError("Original does not match gallery SHA-256")
        with Image.open(io.BytesIO(response.content)) as image:
            rgba = image.convert("RGBA")
            background = Image.new("RGB", image.size, "white")
            background.paste(rgba, mask=rgba.getchannel("A"))
            return background

    def submit(self, row, source, version, predictions):
        payload = dict(sha256=row["sha256"], source=source, version=version,
                       predictions=predictions)
        self.request("POST", f"/{row['id']}/results", json=payload)


class Scan:
    def __init__(self, gallery, cache, *, aliases=None, pixai=None, ccip=None, refresh=False):
        self.gallery = gallery
        self.cache = cache
        self.aliases = aliases
        self.pixai = pixai
        self.ccip = ccip
        self.refresh = refresh
        cache.executescript("""
            CREATE TABLE IF NOT EXISTS feature(
                sha TEXT, model TEXT, vector BLOB, PRIMARY KEY (sha,model)
            ) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS sent(
                gallery TEXT, image INTEGER, source TEXT, fingerprint TEXT,
                PRIMARY KEY (gallery,image,source)
            ) WITHOUT ROWID;
        """)

    def vector(self, row, original):
        key = row["sha256"], CCIP
        saved = self.cache.execute("SELECT vector FROM feature WHERE sha=? AND model=?", key).fetchone()
        if saved:
            return np.frombuffer(saved[0], dtype="<f4")
        vector = self.ccip.encode(original())
        with self.cache:
            self.cache.execute("INSERT OR REPLACE INTO feature VALUES (?,?,?)",
                               (*key, vector.astype("<f4").tobytes()))
        return vector

    def send(self, row, source, version, inputs, predict):
        key = self.gallery.url, row["id"], source
        fingerprint = digest([version, row["sha256"], inputs])
        saved = self.cache.execute(
            "SELECT fingerprint FROM sent WHERE gallery=? AND image=? AND source=?", key
        ).fetchone()
        if not self.refresh and saved == (fingerprint,):
            return False
        results = predict()
        # An empty first scan has no existing suggestions to withdraw.
        if results or saved or self.refresh:
            self.gallery.submit(row, source, version, results)
        with self.cache:
            self.cache.execute("INSERT OR REPLACE INTO sent VALUES (?,?,?,?)", (*key, fingerprint))
        return True

    def process(self, row):
        image = None

        def original():
            nonlocal image
            if image is None:
                image = self.gallery.original(row)
            return image

        changed = False
        if self.aliases is not None:
            predictions = metadata_tags(row["pixiv_tags"], self.aliases)
            changed |= self.send(row, "pixiv", "aliases-v1", predictions, lambda: predictions)
        if self.pixai:
            changed |= self.send(row, "pixai", PIXAI, None, lambda: self.pixai.predict(original()))
        if self.ccip:
            # Index even without references so the first registration needs no redownload.
            vector = self.vector(row, original)
            matches = [] if row["reference"] or not self.ccip.names else self.ccip.match(vector)
            changed |= self.send(row, "ccip", CCIP, matches, lambda: matches)
        return changed

    def run(self, limit=None):
        if self.ccip:
            self.ccip.build(
                (row["reference"], self.vector(row, lambda: self.gallery.original(row)))
                for row in self.gallery.images(references=True)
            )
            print(f"{len(self.ccip.names)} reference images", flush=True)

        changed = failed = 0
        for row in self.gallery.images(metadata=self.aliases is not None):
            try:
                if self.process(row):
                    changed += 1
                    if changed % 100 == 0:
                        print(f"Processed {changed}", flush=True)
            except (OSError, ValueError, RuntimeError, requests.RequestException) as error:
                # A network exception can contain the signed R2 URL. Keep it out of logs.
                detail = type(error).__name__ if isinstance(error, requests.RequestException) else error
                print(f"Image {row['id']} failed: {detail}", file=sys.stderr)
                failed += 1
                if failed >= 10:
                    break
            if limit and changed + failed >= limit:
                break
        print(f"Processed {changed}, failed {failed}")
        return int(failed != 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True, help="HTTPS gallery root")
    parser.add_argument("--cache", type=Path, default=Path("data/features.db"))
    parser.add_argument("--models", type=Path, default=Path("worker/models"))
    parser.add_argument("--device", choices=["cpu", "cuda"], default="cuda")
    parser.add_argument("--aliases", type=Path, help="Pixiv alias dictionary")
    parser.add_argument("--pixai", action="store_true")
    parser.add_argument("--ccip", action="store_true")
    parser.add_argument("--refresh", action="store_true", help="Re-submit even unchanged results")
    parser.add_argument("--limit", type=int, help="Process at most this many changed images")
    args = parser.parse_args()
    if not (args.aliases or args.pixai or args.ccip):
        parser.error("Choose --aliases, --pixai and/or --ccip")
    if args.limit is not None and args.limit < 1:
        parser.error("--limit must be positive")
    password = os.getenv("FULGORART_PASSWORD")
    if not password:
        parser.error("Set FULGORART_PASSWORD to the gallery password")
    gallery = Gallery(args.url, password)
    args.cache.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(args.cache) as cache:
        scan = Scan(gallery, cache, refresh=args.refresh,
                    aliases=load_aliases(args.aliases) if args.aliases else None,
                    pixai=PixAI(args.models, args.device) if args.pixai else None,
                    ccip=CCIPIndex(args.models, args.device) if args.ccip else None)
        return scan.run(args.limit)


if __name__ == "__main__":
    sys.exit(main())
