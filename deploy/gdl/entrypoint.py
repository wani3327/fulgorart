"""Run gallery-dl directly or expand the Pixiv bookmarks preset."""
import os
from pathlib import Path
import sys
import tomllib
from urllib.parse import urlsplit


def pixiv_args(path, env):
    with path.open("rb") as stream:
        ingest = tomllib.load(stream).get("ingest", {})
    pixiv = ingest.get("pixiv", {}) if isinstance(ingest, dict) else None
    if not isinstance(pixiv, dict) or pixiv.keys() - {"bookmarks_url", "archive", "abort_after", "user_id"}:
        raise ValueError("Check the [ingest.pixiv] settings")

    url = env.get("PIXIV_BOOKMARKS_URL", pixiv.get("bookmarks_url"))
    if not isinstance(url, str) or not url.startswith("https://") or not urlsplit(url).hostname:
        raise ValueError("Set ingest.pixiv.bookmarks_url to an HTTPS URL")
    archive = env.get("GDL_ARCHIVE", pixiv.get("archive", "pixiv.arc"))
    if not isinstance(archive, str) or archive in ("", ".", "..") or "/" in archive:
        raise ValueError("Expected an archive filename inside gdl/state")
    if any(c in url or c in archive for c in ("\0", "\r", "\n")):
        raise ValueError("Invalid character in download settings")

    count = pixiv.get("abort_after", 20)
    if "GDL_ABORT_AFTER" in env:
        raw = env["GDL_ABORT_AFTER"]
        count = int(raw) if raw.isdecimal() else None
    if type(count) is not int or not 1 <= count <= 4294967295:
        raise ValueError("Expected a positive integer for ingest.pixiv.abort_after")
    return ["--download-archive", f"/state/{archive}", "-A", str(count),
            "--write-metadata", "-D", "/staging", url]


def main(args):
    if args[:1] == ["pixiv"]:
        if len(args) != 1:
            sys.exit("The pixiv preset takes no arguments")
        try:
            args = pixiv_args(Path("/config/config.toml"), os.environ)
        except tomllib.TOMLDecodeError:
            sys.exit("Invalid TOML in /config/config.toml")
        except (OSError, ValueError) as error:
            sys.exit(str(error))
    os.execvp("gallery-dl", ["gallery-dl", *args])


if __name__ == "__main__":
    main(sys.argv[1:])
