# /// script
# requires-python = ">=3.11"
# dependencies = ["boto3==1.40.50", "python-dotenv==1.1.1"]
# ///
"""Check active Fulgorart objects against SQLite without changing either store."""
import argparse
import base64
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
from pathlib import Path
import sqlite3
import sys
import tomllib


def inspect_object(s3, bucket, key, expected, full):
    params = dict(Bucket=bucket, Key=key)
    try:
        if expected and full:
            obj = s3.get_object(**params)
            with closing(obj["Body"]) as body:
                digest = hashlib.sha256()
                size = 0
                for chunk in iter(lambda: body.read(1024 * 1024), b""):
                    size += len(chunk)
                    digest.update(chunk)
                checksum = digest.hexdigest()
        elif expected:
            try:
                obj = s3.head_object(**params, ChecksumMode="ENABLED")
            except Exception as exc:
                # Some S3-compatible endpoints reject checksum mode.
                if error_code(exc) not in ("InvalidArgument", "InvalidRequest", "NotImplemented", "501"):
                    raise
                obj = s3.head_object(**params)
            size = obj["ContentLength"]
            encoded = obj.get("ChecksumSHA256")
            checksum = None
            if encoded and obj.get("ChecksumType") != "COMPOSITE" and "-" not in encoded:
                checksum = base64.b64decode(encoded, validate=True).hex()
        else:
            return "ok" if s3.head_object(**params)["ContentLength"] > 0 else "empty"
        if size <= 0:
            return "empty"
        if size != expected[0]:
            return f"size_mismatch expected={expected[0]} actual={size}"
        if not checksum:
            return "size_only"
        return "verified" if checksum == expected[1].lower() else "hash_mismatch"
    except Exception as exc:
        code = error_code(exc)
        if code in ("404", "NoSuchKey", "NotFound"):
            return "missing"
        return f"error code={code}"


def error_code(exc):
    return str(getattr(exc, "response", {}).get("Error", {}).get("Code", type(exc).__name__))


def audit(db, s3, bucket, full=False, workers=2):
    rows = db.execute("""
        SELECT id, s3_key_base, file_size, sha256 FROM image_asset
        WHERE deleted_at IS NULL AND upload_expires_at IS NULL ORDER BY id
    """).fetchall()  # Release the SQLite read lock before network requests.

    def check(row):
        asset, base, size, digest = row
        results = {}
        for kind in ("original", "thumbnail"):
            key = base.removeprefix("r2://") + "/" + kind
            expected = (size, digest) if kind == "original" else None
            results[kind] = inspect_object(s3, bucket, key, expected, full)
        return asset, results

    counts = Counter()
    with ThreadPoolExecutor(max_workers=workers) as pool:
        for n, (asset, results) in enumerate(pool.map(check, rows), 1):
            for kind, result in results.items():
                if result in ("ok", "verified", "size_only"):
                    counts[result] += 1
                else:
                    counts["errors" if result.startswith("error ") else "issues"] += 1
                    print(f"asset={asset} object={kind} {result}", flush=True)
            if n % 500 == 0:
                print(f"checked={n}/{len(rows)}", file=sys.stderr, flush=True)
    print(f"assets={len(rows)} originals_verified={counts['verified']} "
          f"size_only={counts['size_only']} thumbnails_nonempty={counts['ok']} "
          f"issues={counts['issues']} errors={counts['errors']}")
    return 2 if counts["errors"] else int(bool(counts["issues"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--full", action="store_true", help="download and hash every original")
    parser.add_argument("--workers", type=int, choices=range(1, 9), default=2)
    args = parser.parse_args()
    import boto3
    from botocore.config import Config
    from dotenv import dotenv_values

    settings = tomllib.loads(Path("config/config.toml").read_text())
    secrets = dotenv_values("config/secrets.env", interpolate=False)
    storage = settings["storage"]
    client = boto3.client(
        "s3", endpoint_url=storage["endpoint"], region_name="auto",
        aws_access_key_id=secrets["FULGORART_R2_ACCESS_KEY_ID"],
        aws_secret_access_key=secrets["FULGORART_R2_SECRET_ACCESS_KEY"],
        config=Config(s3={"addressing_style": "path"}, retries={"mode": "standard"}),
    )
    path = Path(settings["database"]["path"]).resolve()
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=30)) as db:
        return audit(db, client, storage.get("bucket", "fulgorart-images"), args.full, args.workers)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"audit failed: {type(exc).__name__}", file=sys.stderr)
        sys.exit(2)
