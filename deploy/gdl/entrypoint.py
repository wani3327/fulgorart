"""Run gallery-dl directly or expand the Pixiv bookmarks preset."""
import os
from pathlib import Path
import sys
import tomllib


def pixiv_args(path, env):
    with path.open("rb") as stream:
        settings = tomllib.load(stream).get("ingest", {}).get("pixiv", {})

    url = env.get("PIXIV_BOOKMARKS_URL", settings.get("bookmarks_url"))
    archive = env.get("GDL_ARCHIVE", settings.get("archive", "pixiv.arc"))
    abort_after = env.get("GDL_ABORT_AFTER", settings.get("abort_after", 20))

    if not url:
        raise ValueError("Set ingest.pixiv.bookmarks_url")
    if archive in ("", ".", "..") or "/" in archive:
        raise ValueError("Expected an archive filename inside gdl/state")

    return [
        "--download-archive", f"/state/{archive}",
        "-A", str(abort_after),
        "--write-metadata",
        "-D", "/staging",
        "--", url,
    ]


def main(args):
    if args == ["pixiv"]:
        try:
            args = pixiv_args(Path("/config/config.toml"), os.environ)
        except (OSError, ValueError) as error:
            sys.exit(str(error))
    os.execvp("gallery-dl", ["gallery-dl", *args])


if __name__ == "__main__":
    main(sys.argv[1:])
