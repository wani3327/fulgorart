#!/usr/bin/env python3
"""Copy an existing deployment's settings into ./config without running shell code."""
import json
import os
from pathlib import Path
import re
import shlex
import sys
import tomllib

# Only explicitly public fields may move out of the protected dotenv file.
FIELDS = {
    "RUST_LOG": "logging.level",
    "FULGORART_DECODE_MEMORY_MIB": "ingest.decode_memory_mib",
    "FULGORART_DB_ENDPOINT": "database.endpoint",
    "FULGORART_WEB_PORT": "web.port",
    "FULGORART_PORT": "web.port",
    "FULGORART_DB_BACKEND": "database.backend",
    "FULGORART_DB_PATH": "database.path",
    "FULGORART_R2_BUCKET": "storage.bucket",
    "FULGORART_R2_ENDPOINT": "storage.endpoint",
    "GDL_CONCURRENCY": "ingest.concurrency",
    "FULGORART_INGESTOR_OUTPUT_DIR": "ingest.output_dir",
    "PIXIV_BOOKMARKS_URL": "ingest.pixiv.bookmarks_url",
    "PIXIV_USER_ID": "ingest.pixiv.user_id",
    "GDL_ARCHIVE": "ingest.pixiv.archive",
    "GDL_ABORT_AFTER": "ingest.pixiv.abort_after",
    "FULGORART_X_REDIRECT_URI": "ingest.x.redirect_uri",
    "FULGORART_X_TOKEN_PATH": "ingest.x.token_path",
    "TAGGER_BATCH_SIZE": "tagger.batch_size",
    "WD14_GENERAL_THRESHOLD": "tagger.general_threshold",
    "WD14_CHARACTER_THRESHOLD": "tagger.character_threshold",
    "WD14_MODEL_PATH": "tagger.model_path",
    "WD14_LABELS_PATH": "tagger.labels_path",
}

# These settings only applied to the retired scheduler. Originals stay in place.
RETIRED = {
    "FULGORART_REMOTE_BATCH_SIZE",
    "FULGORART_GCP_PROJECT_ID",
    "FULGORART_GCP_REGION",
    "FULGORART_CLOUD_RUN_JOB_NAME",
}


def convert(path, settings, secrets):
    for n, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        match = re.fullmatch(r"\s*(?:export\s+)?(\w+)\s*=\s*(.*)", line)
        if not match:
            sys.exit(f"{path}:{n} expected a single-line assignment")
        name, raw = match.groups()
        if name in RETIRED:
            continue
        if name not in FIELDS:
            secrets.append(line)
            continue
        section, key = FIELDS[name].rsplit(".", 1)
        try:
            if "$" in raw or "`" in raw:
                raise ValueError
            value, = shlex.split(raw, comments=True)
            if key in ("port", "decode_memory_mib", "concurrency", "abort_after", "batch_size"):
                value = int(value)
                if value <= 0 or (key == "batch_size" and value > 100):
                    raise ValueError
            elif key == "level":
                if value.lower() not in ("off", "error", "warn", "info", "debug", "trace"):
                    raise ValueError
            elif key.endswith("_threshold"):
                value = float(value)
                if not 0 <= value <= 1:
                    raise ValueError
            elif not value:
                raise ValueError
        except ValueError:
            sys.exit(f"{path}:{n} check {name}, expected a literal value")
        fields = settings.setdefault(section, {})
        if key in fields and fields[key] != value:
            sys.exit(f"Conflicting values for {section}.{key}")
        fields[key] = value


def main():
    os.umask(0o077)
    target = Path("config")
    if target.exists():
        sys.exit("Refusing to overwrite existing config directory")
    settings, secrets = {}, []
    convert(Path(".env"), settings, secrets)
    if Path("ingest.env").exists():
        convert(Path("ingest.env"), settings, secrets)
    gallery = Path.home() / ".config/gallery-dl/config.json"
    data = gallery.read_bytes()
    json.loads(data)
    text = ""
    for section, fields in settings.items():
        text += f"[{section}]\n"
        for key, value in fields.items():
            text += f"{key} = {json.dumps(value, ensure_ascii=False)}\n"
        text += "\n"
    tomllib.loads(text)
    target.mkdir()
    (target / "config.toml").write_text(text)
    (target / "secrets.env").write_text("\n".join(secrets) + "\n")
    (target / "gallery-dl.json").write_bytes(data)
    print("Created config/. Review the files before switching Compose. Originals retained.")


if __name__ == "__main__":
    main()
