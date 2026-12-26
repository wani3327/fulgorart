# fulgorart

A personal art collection manager that grabs liked images from SNS, stores them in Cloudflare R2, tags them with WD14, and exposes a web UI for browsing and manual tag edits.

## Architecture

| Crate | Responsibility |
|---|---|
| `crates/core` | Shared configuration loader and domain types |
| `crates/db` | SQLite access layer and DB config |
| `crates/storage` | Cloudflare R2 / S3 client and R2 config |
| `crates/ingestor` | Independent image-grabber app; lib returns liked images as bytes, bin saves them to a directory |
| `crates/tagger` | Independent WD14 tagger app for local files and URLs |
| `crates/tagger_s3` | WD14 tagger runner for `r2://` keys (downloads from R2/S3 then tags) |
| `crates/web` | Axum web UI and REST API |
| `crates/cli` | Primary orchestration CLI with tool-style subcommands |

## Configuration

Keep these files in `config/` next to `compose.yaml`. For native runs, use
`./config` under the working directory or set `FULGORART_CONFIG_DIR`.

| File | Contents | Compose services |
|---|---|---|
| [config.toml](deploy/config.example/config.toml) | Web port, SQLite path, R2 location, crawler options, WD14 settings and Cloud Run job | web, cli, gdl |
| [secrets.env](deploy/config.example/secrets.env) | Web password, R2 keys and optional native source credentials | web, cli |
| [gallery-dl.json](deploy/config.example/gallery-dl.json) | Native gallery-dl settings, refresh token and cookies | gdl only |

Compose mounts each file read-only. Keep the actual files out of Git. The
database stays on the existing `data` volume at `/data/fulgorart.db`. For
local Cargo runs change `database.path` to a writable local path such as
`./data/fulgorart.db`. If you change `web.port`, match the container port
in the Compose port mapping. Recreate the web container after editing its
configuration with `docker compose up -d --force-recreate web`.

### New installation

From the directory containing the deployment files, run the following commands.

```bash
umask 077
cp -RT --no-clobber config.example config
chmod 700 config
chmod 600 config/{config.toml,secrets.env,gallery-dl.json}
```

Replace the placeholders in all three files. For the Pixiv pipeline, set
`ingest.pixiv.bookmarks_url` and the three `tagger.cloud_run` fields. To use
an existing gallery-dl login, copy your native JSON file to
`config/gallery-dl.json`. The downloader runs as UID 1000 by default. Set
its Compose `user` to the file owner's UID and GID if different.

### Migrate an existing installation

Use the new downloader, CLI and web images together with the matching Compose file and
script. Back up local Compose customizations and preserve your existing
volume, port bindings and downloader UID/GID. Run the migration in the
directory containing the old `.env` and optional `ingest.env` before
switching over. It requires Python 3.11+ and reads the current user's
`~/.config/gallery-dl/config.json`.

```bash
python3 migrate-config.py
# Review config/ privately, then install the updated deployment files and images.
docker compose --profile tools config --quiet
docker compose run --rm -T gdl --version
```

The helper accepts single-line literal settings and retains unrecognized
environment assignments in `secrets.env`. It leaves the originals intact
and refuses to overwrite an existing `config/`. Archive old env files outside
the Compose directory after verification so Compose won't load stale overrides.
Keep any host-specific Compose interpolation variables in the host environment.

### Settings and precedence

Application settings come from `config/config.toml`. Explicit CLI flags take
priority for that invocation. Omitted keys use built-in defaults. Set
`FULGORART_CONFIG_DIR` to select a different configuration directory.
Credentials can come from the process environment or `secrets.env`, in that
order. Both `FULGORART_WEB_PASSWORD` and `FULGORART_PASSWORD` enable Basic Auth.

**Before upgrading**, check that `database.path` points to your existing
database and copy any application overrides into TOML. In particular,
`FULGORART_DB_PATH`, `GDL_CONCURRENCY`, `RUST_LOG` and `WD14_MODEL_PATH` no
longer override TOML. Without a TOML file or explicit configuration directory,
Rust binaries still support legacy environment settings, including Cloud Run
job variables. Native runs load the old `.env` only when both configuration
files are absent.

- `ingest.concurrency` controls simultaneous gallery imports. Start at 1 on small hosts.
- `ingest.decode_memory_mib` sets a best-effort
  budget for image decoding, defaulting to 256 MiB. Images that exceed decoder
  limits are left in place for retry. Total process memory also includes the
  thumbnail encoder, upload buffers, metadata and any FFmpeg processes.
- `tagger.batch_size` controls Cloud Run batches. `tagger.local_batch_size`
  controls local inference. Both accept `--batch-size` on the respective command.
- Explicit WD14 thresholds apply to local inference and are passed to the
  Cloud Run job for each execution. Configure the job's own R2 access and
  model paths separately.
- The X adapter uses `FULGORART_X_CLIENT_ID` and optionally
  `FULGORART_X_CLIENT_SECRET` for confidential clients. Match your OAuth
  callback to `ingest.x.redirect_uri`. The token defaults to `x-token.json`
  beside the CLI database.

### Data volume and logging

The parent of `database.path` is the shared data directory. With Compose the
existing named volume has the following layout.

```text
/data/
  fulgorart.db
  logs/fulgorart.log
  locks/log.lock
  locks/fulgorart.db.upload-XX.lock
  tmp/
```

SQLite manages its own WAL and shared-memory files beside the database.
FFmpeg uses `tmp/` for temporary files. **Stop old importers before switching
all workers to the new layout.** Old and new versions use different lock paths.
Existing lock files are left alone. Once all old workers have stopped, obsolete
`*.db.upload-XX.lock` files at the volume root can be removed. The host Pixiv
script keeps its own run lock in `gdl/state/locks/ingest.lock`.

```toml
[logging]
level = "info"
max_size_mib = 50
```

Local workers append timestamped events to the same file and retain console
output. The Pixiv script forwards downloader output through the CLI. Cloud Run
builds use Cloud Logging. Levels are `off`, `error`, `warn`, `info`, `debug`
and `trace`. CLI summaries remain visible even when file logging is filtered.
Workers rotate the log weekly at the first startup or write after Monday
00:00 UTC, or sooner if the next entry would exceed the size limit.
Archives remain until you remove them manually. The legacy
`retention_days` setting is ignored. Monitor available disk space and keep the
volume private because logs can contain filenames, URLs and error details.

```bash
docker compose exec web tail -F /data/logs/fulgorart.log
```

### Ingest liked posts (`cli ingestor <service>`)

```bash
cli ingestor x login             # once: open the URL, approve, paste the redirected URL back
cli ingestor x --dry-run         # list what would be imported
cli ingestor x                   # import new likes (stops at already-imported ones)
cli ingestor x --max-pages 0 --full   # first full backfill / fill gaps (X bills per post read)
```

In Docker: `docker compose run --rm cli ingestor x login`. Images go to R2 with
thumbnails and get queued for tagging, like `gallery-dl` imports.

## Build and validate

The video import tests use `ffmpeg` and `ffprobe` from FFmpeg on your `PATH`.

```bash
cargo build
cargo test
cargo clippy --all-targets --all-features
```

## Run the independent ingestor app

Save grabbed liked images into a directory:

```bash
cargo run --bin fulgorart-ingestor -- ./data/ingestor
# or set ingest.output_dir in config.toml and omit the argument
```

The binary saves files under `<output-dir>/<source_type>/<source_post_id>/`.

## Run the tagger app

```bash
# local files
cargo run --bin fulgorart-tagger -- ./image.jpg ./other.png

# URLs
cargo run --bin fulgorart-tagger -- https://example.com/a.jpg

# R2 keys
cargo run --bin fulgorart-tagger-s3 -- r2://images/pixiv/2026/05/20/hash.jpg
```

## Run the web server

```bash
cargo run --bin fulgorart-web
# or
make run-web
```

Then open `http://localhost:3000`. The gallery links to `/dashboard` for
collection totals and the latest tagging job per image. Last ingest uses the
creation time of the newest stored image per site. A promoted image counts under its new site
with its original creation time. Uploads in progress are counted separately.

### Browse the library

- Search for space-separated tags and prefix exclusions with `-`. Under
  **Filters**, combine a site, artist, import dates (inclusive, UTC), minimum
  dimensions, rating and tagging status. Sort by import time, post date,
  pixel count or shuffle. Shuffle keeps the same order until you reshuffle
  or submit a new search.
- Use **Artists** or **Tags** to browse by image count or name and open a
  matching gallery. Counts include each image in a multi-image post.
  The site link beside an artist opens their external profile in a new tab
  when available. You can also find it in their gallery and on individual images.
- Click a post badge to expand its matching images. On an image page, use
  the arrow keys or swipe to navigate within the results. Back to gallery
  restores the search, loaded pages, expanded posts and scroll position.
- Click the image or press `F` for full screen. Zoom with the wheel or
  `+` and `-`, drag to pan, use `0` to fit, and press Escape to close.
  The detail page shows available source metadata, an original post link,
  and tag categories with WD14 scores or manual attribution.
- **Content limit** and **Blur** are preferences saved in this browser.
  A limit hides unrated images too. Blur covers every image without a
  general rating until you reveal it on the detail page. Ratings depend
  on the stored tags and may be inaccurate.
- **Move to trash** hides one image from the gallery, dashboard and new
  tagging batches. Open it under **Trash** to restore it. Files, tags and
  duplicate detection are retained indefinitely. No R2 objects are removed.

Templates and static assets are read from `crates/web/templates` and
`crates/web/assets` on each request.

## CLI usage

### Import local images and videos

Pass a file or folder to `cli local`. No metadata files are needed. For a
native build, use `cargo run --bin fulgorart-cli -- local` with the same arguments.

```bash
cli local ./photo.jpg --author "Ada" --title "Morning light"
cli local ./clip.mp4 --author "Ada" --title "Sketch process"
cli local ./media

# Import a multi-image post with its original source information
cli local ./pages \
  --source-type pixiv \
  --source-post-id 12345 \
  --source-post-url https://www.pixiv.net/artworks/12345 \
  --author-id 42 --author-name "Ada" --caption "Two sketches"

# With Docker Compose, mount your files read-only
docker compose run --rm -v "$PWD/media:/media:ro" cli local /media
```

The CLI scans folders recursively and accepts a mix of images and videos.
Original files stay on disk. Each new item gets a SQLite record, and the CLI
uploads the original and its thumbnail to R2. If a file fails, the CLI continues
with the remaining files and exits with an error.

- **Images** (JPEG, PNG, GIF and WebP) get WebP thumbnails up to 480 pixels
  wide and 1920 pixels tall, without upscaling, and enter the automatic tagging queue.
- **Videos** (MP4, M4V, MOV, WebM, MKV, AVI, OGV, MPG, MPEG, WMV and FLV)
  get looping GIF previews from the first three seconds, at 8 frames per
  second and up to 320 pixels on the longest side. Videos use **manual tags
  only**. Open the video in the gallery to add or remove tags. Playback depends
  on the browser's support for the original format and codec. Use **Download
  original** for other formats.

Native video imports require `ffmpeg` and `ffprobe` on your `PATH`. The CLI
Docker image includes both. Image imports work without FFmpeg.

All metadata flags are optional and apply to the whole command. By default,
each distinct file gets its own post under `local`, using its SHA-256 as the
post ID. Supply `--post-id` to group files into one post and `--post-url` to
link to the original. An author name doubles as the author ID unless you
provide `--author-id`. Reusing a source and post ID keeps the existing post's
metadata.

### Other commands

```bash
# Process pending tag jobs with local WD14
cargo run --bin fulgorart-cli -- tagger-tool --batch-size 20

# Import files downloaded by gallery-dl (metadata from --write-metadata sidecars)
cargo run --bin fulgorart-cli -- gallery-dl --remove-imported ./staging

# Tag pending jobs on the Cloud Run tagger job
cargo run --bin fulgorart-cli -- remote-tagger --max-batches 1
```

### Duplicate images

The CLI compares SHA-256 hashes across importers. If the same image appears
on multiple sites, **Fanbox > Pixiv > X** (including legacy `twitter`).
A higher-priority match prints `promoted` and links the stored image to the
incoming post. The image ID, original filename and download URL, R2 keys,
tags and jobs stay intact. Equal priority and unranked sites keep the existing
post. No image bytes are uploaded again for a completed duplicate.

## Pixiv bookmarks pipeline (gallery-dl)

```
gallery-dl (fulgorart-gdl) ──▶ gdl/staging: x.png + x.png.json ──▶ cli gallery-dl ──▶ R2 + DB ──▶ cli remote-tagger
```

`deploy/ingest-pixiv.sh` runs the three steps with the services in
`deploy/compose.yaml`:

1. **download**: the `gdl` service (image `fulgorart-gdl`, `deploy/gdl/`) runs
   gallery-dl with `--download-archive gdl/state/pixiv.arc -A 20
   --write-metadata`. Bookmarks come newest first and `-A 20` stops after 20
   already-downloaded files in a row, so a routine run only looks at the newest
   few bookmarks. Each file gets a metadata sidecar, `x.png.json`.
2. **import**: `cli gallery-dl --remove-imported /staging` stores each file via
   the shared import path (also used by `cli ingestor x`): rejects files that
   don't decode (e.g. truncated downloads), dedups by sha256, uploads original +
   thumbnail to R2, queues a tag job. Stored and duplicate files are removed
   from staging; anything left there needs attention. If an upload fails, the
   image's DB row is released, so the next run retries it.
3. **tag**: `cli remote-tagger`.

After an interruption, rerun `./ingest-pixiv.sh`. The importer scans staging
again even if the download archive skips those files. It processes one image
at a time by default to limit memory use. For parallel uploads, set
`concurrency = 2` under `[ingest]` in `config/config.toml` or run `cli gallery-dl --concurrency 2 /staging`.
Local and gallery imports stream file hashing and uploads from disk. Completed
duplicates skip thumbnail generation. Even with parallel uploads, the CLI
builds one preview at a time. It reads ordinary PNGs row by row and decodes
most JPEGs at reduced resolution. Progressive JPEGs and formats that need a
full image buffer can use more memory.

If the SHA-256 matches an `uploading` row, it
rewrites the original and thumbnail at the existing keys before queuing the
job. Keep the staged image and metadata until this succeeds. File locks
under `locks/` serialize uploads with the same SHA-256 prefix. Upgrade all importers sharing
that database before relying on the lock.

The metadata reader only needs `category` and `id`; everything else is optional
and unknown fields are ignored, so gallery-dl updates don't break imports.
Pixiv is mapped exactly; other gallery-dl sites get a best-effort mapping.
`cli gallery-dl <dir> <dump.json>` still accepts a `gallery-dl -J` dump.

The downloader reads `[ingest.pixiv]` from the read-only TOML mount using
Python's built-in `tomllib` inside the image. Set `bookmarks_url`, `archive` and
`abort_after` in this table. Only the migration helper requires host Python.

Run `docker compose run --rm gdl pixiv` to download only. Other arguments
pass through to gallery-dl, for example `docker compose run --rm gdl --version`.

### Run on a configured host

```bash
# From the Compose directory after completing configuration
mkdir -p gdl/state gdl/staging gdl/cache
# reuse an existing archive so already-downloaded bookmarks aren't fetched again
cp -n ~/gdl-archives/pixiv.arc gdl/state/pixiv.arc
docker compose --profile tools pull
./ingest-pixiv.sh
```

The gallery-dl config (site tokens/cookies) is mounted read-only from
`config/gallery-dl.json` into the `gdl` container only and is never baked into
the image. gallery-dl's version is pinned in `deploy/gdl/Dockerfile`; bump it
there to update (the image rebuilds on push to `main`).

## REST API

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/images` | List images (`?include=tag1,tag2&exclude=tag3&page=1&per_page=20`) |
| `GET` | `/api/images/:id` | Get one image with tags |
| `POST` | `/api/images/:id/tags` | Add tag `{"tag":"name"}` |
| `DELETE` | `/api/images/:id/tags/:tag_id` | Remove tag |
| `GET` | `/api/tags` | List all tags (`?q=search`) |
