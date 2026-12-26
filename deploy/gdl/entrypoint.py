"""Run gallery-dl directly or expand the Pixiv bookmarks preset."""
from datetime import datetime, timezone
import fcntl
import os
import signal
import subprocess
from pathlib import Path
import sys
import tomllib


def pixiv_command(path):
    with path.open("rb") as stream:
        config = tomllib.load(stream)
    settings = config.get("ingest", {}).get("pixiv", {})

    url = settings.get("bookmarks_url")
    archive = settings.get("archive", "pixiv.arc")
    abort_after = settings.get("abort_after", 20)

    if not url:
        raise ValueError("Set ingest.pixiv.bookmarks_url")
    if archive in ("", ".", "..") or "/" in archive:
        raise ValueError("Expected an archive filename inside gdl/state")

    logging = config.get("logging", {})
    size = logging.get("max_size_mib", 50)
    if type(size) is not int or size < 1:
        raise ValueError("Expected a positive integer for logging.max_size_mib")
    return [
        "--download-archive", f"/state/{archive}",
        "-A", str(abort_after),
        "--write-metadata",
        "-D", "/staging",
        "--", url,
    ], 0 if logging.get("level") == "off" else size * 1024**2


def append_log(path, data, limit):
    # A separate lock remains stable when the active file is renamed.
    with path.with_suffix(".lock").open("ab") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        now = datetime.now(timezone.utc)
        if path.exists():
            info = path.stat()
            last = datetime.fromtimestamp(info.st_mtime, timezone.utc)
            new_week = last.isocalendar()[:2] < now.isocalendar()[:2]
            if info.st_size and (new_week or info.st_size + len(data) > limit):
                stamp = now.strftime("%Y%m%dT%H%M%S%fZ")
                archive = path.with_name(f"{path.stem}-{stamp}.log")
                index = 0
                while archive.exists():
                    index += 1
                    archive = path.with_name(f"{path.stem}-{stamp}-{index}.log")
                path.rename(archive)
        with path.open("ab") as stream:
            stream.write(data)


def run_logged(command, path, limit):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          env={**os.environ, "PYTHONUNBUFFERED": "1"}) as child:
        previous = signal.signal(signal.SIGTERM, lambda sig, frame: child.send_signal(sig))
        try:
            for chunk in iter(lambda: child.stdout.readline(65536), b""):
                sys.stdout.buffer.write(chunk)
                sys.stdout.buffer.flush()
                append_log(path, chunk, limit)
            status = child.wait()
            return status if status >= 0 else 128 - status
        except BaseException:
            child.kill()
            raise
        finally:
            signal.signal(signal.SIGTERM, previous)


def main(args):
    if args == ["pixiv"]:
        try:
            args, limit = pixiv_command(Path("/config/config.toml"))
            if limit:
                return run_logged(["gallery-dl", *args], Path("/state/logs/gallery-dl.log"), limit)
        except (OSError, ValueError) as error:
            sys.exit(str(error))
    os.execvp("gallery-dl", ["gallery-dl", *args])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
