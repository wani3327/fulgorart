# fulgorart

A personal art collection manager that grabs liked images from SNS, stores them on disk or in Cloudflare R2, tags them with WD14, and exposes a web UI for browsing and manual tag edits.

## Architecture

| Crate | Responsibility |
|---|---|
| `crates/core` | Shared configuration loader and domain types |
| `crates/db` | SQLite access layer and DB config |
| `crates/storage` | Local filesystem, R2 / S3 client, signed transfers and previews |
| `crates/ingestor` | Independent image-grabber app; lib returns liked images as bytes, bin saves them to a directory |
| `crates/tagger` | WD14 inference library |
| `crates/web` | Axum gallery, browser API and optional worker API |
| `crates/engine` | Shared import, queue and prediction workflows |
| `crates/cli` | Desktop command-line entry point |
| `crates/android` | JNI bridge and native library operations |
| [Android](android/README.md) | Kotlin and Jetpack Compose application |

The web server and local CLI use the same SQLite file. A remote CLI connects to
the web server over HTTPS for metadata and job claims. It reads files on its
own machine and transfers media directly to R2 with short-lived signed requests.
Keep each downloader's archive, cache and staging directory on that machine.

## New local library on PC

Create `config/config.toml` in the project directory with these settings.

```toml
[database]
backend = "sqlite"
path = "./data/fulgorart.db"

[storage]
backend = "local"
path = "./data/media"
```

Run both commands from the same directory. The gallery listens on port 3000
on all interfaces. Set `FULGORART_WEB_PASSWORD` before allowing network access.

```sh
cargo run -p fulgorart-cli -- import local /path/to/art
cargo run -p fulgorart-web
```

This configuration needs no R2 credentials. The filesystem stores original
bytes and previews under generated keys. Use a dedicated, private media
directory outside your import folders. Back it up with the SQLite database.
For Compose, set both paths under the shared `/data` volume.
The web server serves local originals and thumbnails via its existing auth
middleware, including byte ranges for videos. Remote worker routes require R2.

### Storage compatibility

Omitting `storage.backend` keeps the existing R2 behavior. Set it to `"r2"`
to select R2 explicitly. Migration 011 records the library location on first
use, using the canonical local path or the R2 endpoint and bucket.
Use the same location in each process. Existing libraries containing media
must open with their original R2 settings. A different location requires a
separate database. Changing settings does not copy or synchronize libraries.
Stop old writers and back up the database and media before upgrading.

For Android setup, sharing, tagging and APK builds see the [Android guide](android/README.md).

## Optional desktop recognition

[Set up the desktop worker](worker/README.md) to map Pixiv tags, run PixAI v1.0 alongside WD14 and match character references with CCIP. The web UI has a **Review tags** queue and per-image reference controls. Models and cached vectors stay on your desktop.

## Configuration

Keep these files in `config/` next to `compose.yaml`. For native runs, use
`./config` under the working directory or set `FULGORART_CONFIG_DIR`.

| File | Contents | Compose services |
|---|---|---|
| [config.toml](deploy/config.example/config.toml) | Web port, database backend, R2 location, crawler options and WD14 settings | web, cli, gdl |
| [secrets.env](deploy/config.example/secrets.env) | Web password, R2 keys, optional worker token and source credentials | web, cli |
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
`ingest.pixiv.bookmarks_url`. To use
an existing gallery-dl login, copy your native JSON file to
`config/gallery-dl.json`. The downloader runs as UID 1000 by default. Set
its Compose `user` to the file owner's UID and GID if different.

### Upgrade and rollback

1. Stop the old schedulers, importers, taggers and web server. Back up SQLite,
   verify that the backup restores, and retain matching configuration, downloader
   archives, staged files and image versions. Keep a copy of new inputs until
   you have verified the upgrade.
2. Update callers to group local files, gallery-dl and source adapters under
   `cli import`. Use `cli tag` for queued work and repeat `--input` for explicit
   predictions. The old top-level commands and separate tagger binaries are gone.
3. Start the updated web server with `FULGORART_WORKER_TOKEN` unset. Opening
   SQLite applies migration 006 automatically. **Keep legacy writers stopped**
   because they cannot respect leases. Verify local import, tagging and browsing.
4. Configure worker access below. Test one remote import and a small tagging
   batch, then enable external timers. Monitor queue status in `/dashboard`,
   worker memory, failures and expired leases.

To roll back, stop all new writers and timers, disable worker access and
save a copy of the migrated database. Restore the verified pre-upgrade
backup alongside the matching application versions and configuration.
Reconcile downloader archives and replay any later imports from saved inputs.
Changes since the backup, including manual tags, require separate recovery.
Leave R2 objects in place until you finish reconciling.

### Remote workers

Keep the web server on SQLite. The worker routes under `/api/v1/worker` are
disabled until you set a strong random `FULGORART_WORKER_TOKEN` on the server.
Workers use the same secret as a Bearer token. Browser Basic Auth stays separate.

Expose the service through a private HTTPS proxy on the tailnet. Restrict
access to trusted devices. Configure the proxy to overwrite `X-Forwarded-Proto`
with `https`. In the web server's `secrets.env`, set `FULGORART_TRUSTED_PROXY`
to the immediate peer IP seen by the server. With a loopback-only published
Compose port this can be the Docker bridge gateway. Verify the address and
ensure only the proxy can reach the listener through that peer. Recheck after
network changes. With no trusted proxy configured, direct development requests
must originate on loopback and omit the forwarded header.

On a worker, use its own `config/config.toml` and put only the required secrets
in `config/secrets.env`. Import and queue access require the worker token.
R2 credentials stay on the server for these operations.

```toml
[database]
backend = "remote"
endpoint = "https://gallery.example.ts.net"
```

The endpoint is the server origin. Legacy environment equivalents are
`FULGORART_DB_BACKEND` and `FULGORART_DB_ENDPOINT`. SQLite is the default
when compiled in. A remote-only build defaults to remote and needs an endpoint
for database operations. The CLI allows HTTP for loopback development.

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
Rust binaries still support legacy environment settings, including standalone remote
worker variables. Native runs load the old `.env` only when both configuration
files are absent.

- `ingest.concurrency` controls simultaneous gallery imports. Start at 1 on small hosts.
- `ingest.decode_memory_mib` sets a best-effort
  budget for image decoding, defaulting to 256 MiB. Images that exceed decoder
  limits are left in place for retry. Total process memory also includes the
  preview encoders, upload buffers, metadata and any FFmpeg processes.
- `tagger.batch_size` sets the queue batch size (1–100, default 20). Override it
  with `--batch-size`. Remove the older `local_batch_size`
  after copying its value to `batch_size` because it takes precedence during
  migration. The deprecated `[tagger.cloud_run]` table is ignored with a warning.
- Configure thresholds, labels and model paths on each machine doing inference.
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
  tmp/
```

SQLite manages its own WAL and shared-memory files beside the database.
FFmpeg uses `tmp/` for temporary files. SQLite leases coordinate imports and
tag jobs. Old upload lock files are unused and left in place. The host Pixiv
script keeps its own run lock in `gdl/state/locks/ingest.lock`.

```toml
[logging]
level = "info"
max_size_mib = 50
```

Local workers append timestamped events to the same file and retain console
output. Remote workers write to their own local logs. Levels are `off`, `error`, `warn`, `info`, `debug`
and `trace`. CLI summaries remain visible even when file logging is filtered.

The `gdl pixiv` preset copies combined downloader output to
`deploy/gdl/state/logs/gallery-dl.log` on the host. It uses the same size limit
and respects `level = "off"`. Other levels keep all downloader output. Direct
gallery-dl commands pass through without logging.

Workers rotate the log weekly at the first startup or write after Monday
00:00 UTC, or sooner if the next entry would exceed the size limit.
Archives remain until you remove them manually. The legacy
`retention_days` setting is ignored. Monitor available disk space and keep the
volume private because logs can contain filenames, URLs and error details.

```bash
docker compose exec web tail -F /data/logs/fulgorart.log
# From deploy/ on the host
tail -F gdl/state/logs/gallery-dl.log
```

### Ingest liked posts (`cli import ingestor <service>`)

```bash
cli import ingestor x login             # once: open the URL, approve, paste the redirected URL back
cli import ingestor x --dry-run         # list what would be imported
cli import ingestor x                   # import new likes (stops at already-imported ones)
cli import ingestor x --max-pages 0 --full   # first full backfill / fill gaps (X bills per post read)
```

In Docker, use `docker compose run --rm cli import ingestor x login`.
Login works without database access. A dry run needs a valid token and an
existing database. It skips media downloads and credential refreshes.

## Build and validate

Use `fulgorart-cli` for native builds. The examples use the container shorthand
`cli`. The default build enables `import,tag,sqlite,remote`. Choose a smaller
build with `cargo build --release --locked -p fulgorart-cli --no-default-features --features import,sqlite`
or substitute one of the feature sets below.

| Features | Use |
|---|---|
| `import,sqlite` | Local importer |
| `import,remote` | Remote importer |
| `tag,sqlite` | Local queue worker |
| `tag,remote` | Remote queue worker |
| `import,tag,remote` | Desktop client |
| `tag` | Standalone predictions only |

The `jibago/fulgorart-cli` image has three variants. Compose uses `:importer`
with both backends and FFmpeg. Use `:latest` for the full CLI including WD14
and ONNX Runtime, and `:remote-tagger` for the remote worker with Tailscale.
Native video tests require `ffmpeg` and `ffprobe` on your `PATH`.

```bash
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked
python3 -m unittest discover -s deploy
python3 -m unittest discover -s deploy/gdl
```

For the cross-process smoke test, build the full CLI and web binary with
`cargo build --release --workspace --locked` and run
`python3 tests/distributed.py target/release`. The test uses temporary SQLite
and a loopback object store. Set `ORT_DYLIB_PATH` to include deterministic
inference and `BENCH_IMPORT=1` to measure peak RSS with GNU time and FFmpeg.
Set `REMOTE_CLI` to the path of a separate `import,tag,remote` build to check
the remote-only defaults.

## Run the independent ingestor app

Save grabbed liked images into a directory:

```bash
cargo run --bin fulgorart-ingestor -- ./data/ingestor
# or use ingest.output_dir and omit the argument
```

The binary saves files under `<output-dir>/<source_type>/<source_post_id>/`.

## Tag images

```bash
cli tag
cli tag --batch-size 20 --max-batches 5
FULGORART_CLI_TAG=latest docker compose run --rm cli tag --max-batches 1

cli tag --input ./image.jpg --input ./other.png
cli tag --input https://example.com/a.jpg
cli tag --input r2://images/example/original
```

The queue worker claims image batches until the queue is empty or the batch
limit is reached. An empty queue succeeds without loading WD14. Workers renew
ten-minute leases every two minutes. Other workers can reclaim expired jobs.
A successful job stores predictions and the highest-scoring rating atomically
while preserving manual tags. Failed jobs stay visible for deliberate retry.
Trashed media and videos are excluded from automatic tagging.
To bound padding memory, WD14 first downsamples images whose longest edge
exceeds 2048 pixels. Scores near a threshold may change for those images.

Explicit inputs produce JSON Lines without database access. Queue flags are
invalid in this mode. For `r2://` inputs, configure the R2 endpoint, bucket
and access keys on the prediction machine. Native inference needs ONNX Runtime
(`ORT_DYLIB_PATH`), a WD14 model (`tagger.model_path`) and the matching labels
(`tagger.labels_path`).

Schedule `cli tag` independently using an external timer. For a scheduled
container, see [Cloud Run and Tailscale setup](docs/cloud-worker.md).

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
- **Move to trash** hides an image or video from the gallery, dashboard and
  new tagging batches. Files and tags stay intact. Open the item in **Trash**
  to restore it. Nothing expires automatically.
- **Empty Trash** permanently removes every item in Trash, including those
  hidden by filters or content limits. Review the total before confirming.
  If another tab changes the contents, reload and confirm again.
  The library removes the media records, tag assignments and tagging jobs,
  then deletes unshared originals and previews from the configured store. The web app's R2
  credentials need object deletion permission. If cleanup fails or is
  interrupted, return to **Trash** and select **Retry cleanup**. This only
  retries pending files. Newly trashed items remain restorable.

Posts and authors remain after deletion. X still recognizes completed posts,
and retrying an incomplete post skips permanently deleted media positions.
Keep gallery-dl's download archive. It avoids repeat downloads, including for
older imports without position metadata. Replayed files with known source
positions are skipped by the importer. The same bytes from an unrelated post
can be imported again after permanent deletion.

Templates and static assets are read from `crates/web/templates` and
`crates/web/assets` on each request.

## CLI usage

### Import local images and videos

Pass a file or folder to `cli import local`. No metadata files are needed. For a
native build, use `cargo run --bin fulgorart-cli -- import local` with the same arguments.

```bash
cli import local ./photo.jpg --author "Ada" --title "Morning light"
cli import local ./clip.mp4 --author "Ada" --title "Sketch process"
cli import local ./media

# Import a multi-image post with its original source information
cli import local ./pages \
  --source-type pixiv \
  --source-post-id 12345 \
  --source-post-url https://www.pixiv.net/artworks/12345 \
  --author-id 42 --author-name "Ada" --caption "Two sketches"

# With Docker Compose, mount your files read-only
docker compose run --rm -v "$PWD/media:/media:ro" cli import local /media
```

The CLI scans folders recursively and accepts a mix of images and videos.
Original files stay on disk. Each new item gets a SQLite record, and the CLI
saves the original and its previews to the configured store. If a file fails, the CLI continues
with the remaining files and exits with an error.

- **Images** (JPEG, PNG, GIF and WebP) get WebP thumbnails up to 480 pixels
  wide and 1920 pixels tall. The carousel and detail page use a second WebP at
  `<key>/carousel`, up to 1280 pixels wide and 5120 pixels tall at quality 82.
  Neither preview is upscaled. File size varies with image detail. Older items
  fall back to thumbnails until a carousel object exists. Full screen uses the
  original. Images enter the automatic tagging queue.
- **Videos** (MP4, M4V, MOV, WebM, MKV, AVI, OGV, MPG, MPEG, WMV and FLV)
  get looping GIF previews from the first three seconds, at 8 frames per
  second and up to 320 pixels on the longest side. Videos use **manual tags
  only**. Open the video in the gallery to add or remove tags. Playback depends
  on the browser's support for the original format and codec. Use **Download
  original** for other formats.

Native video imports require `ffmpeg` and `ffprobe` on your `PATH`. The full
and importer CLI images include both. Image imports work without FFmpeg.

All metadata flags are optional and apply to the whole command. By default,
each distinct file gets its own post under `local`, using its SHA-256 as the
post ID. Supply `--post-id` to group files into one post and `--post-url` to
link to the original. An author name doubles as the author ID unless you
provide `--author-id`. Reusing a source and post ID keeps the existing post's
metadata.

### Duplicate images

The CLI compares SHA-256 hashes across importers. If the same image appears
on multiple sites, **Fanbox > Pixiv > X** (including legacy `twitter`).
A higher-priority match prints `promoted` and links the stored image to the
incoming post. The image ID, original filename and download URL, R2 keys,
tags and jobs stay intact. Equal priority and unranked sites keep the existing
post. No image bytes are uploaded again for a completed duplicate.

## Pixiv bookmarks pipeline (gallery-dl)

```
gallery-dl → gdl/staging (x.png + x.png.json) → cli import gallery-dl → R2 + SQLite
```

`deploy/ingest-pixiv.sh` runs two steps with the services in
`deploy/compose.yaml`, then exits.

1. The `gdl` service runs gallery-dl with the downloader's own archive, metadata
   sidecars and a default stop after 20 consecutive archived files. Bookmarks
   arrive newest first.
2. `cli import gallery-dl --remove-imported /staging` validates downloads,
   uploads originals and previews, and queues images for tagging. It removes
   stored files and completed duplicates from staging. Failed, rejected or
   busy items stay for retry. The import still runs after a download failure.

After an interruption, rerun `./ingest-pixiv.sh`. The importer scans staging
again even if the download archive skips those files. It processes one image
at a time by default to limit memory use. For parallel uploads, set
`concurrency = 2` under `[ingest]` in `config/config.toml` or run `cli import gallery-dl --concurrency 2 /staging`.
Local and gallery imports stream file hashing and uploads from disk. Completed
duplicates skip thumbnail generation. Even with parallel uploads, the CLI
builds one preview at a time. It reads ordinary PNGs row by row and decodes
most JPEGs at reduced resolution. Progressive JPEGs and formats that need a
full image buffer can use more memory.

A database claim reserves the SHA-256 before upload. When another worker
owns the claim, keep the input and retry later. Uploads renew every two
minutes. After a crash, the ten-minute lease expires and a new attempt gets
fresh object keys. The SQLite view `cleanup_candidates` lists abandoned
key bases older than 24 hours with no current asset reference. Cleanup
is manual. Recheck references before removing an original and its previews,
especially after restoring backups.

The metadata reader only needs `category` and `id`; everything else is optional
and unknown fields are ignored, so gallery-dl updates don't break imports.
Pixiv is mapped exactly; other gallery-dl sites get a best-effort mapping.
`cli import gallery-dl <dir> <dump.json>` still accepts a `gallery-dl -J` dump.

The downloader reads `[ingest.pixiv]` from the read-only TOML mount using
Python's built-in `tomllib` inside the image. Set `bookmarks_url`, `archive`
and `abort_after` there.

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

### Update management scripts and audit R2

Copy [pull-scripts.sh](deploy/pull-scripts.sh) into the deployment directory
once. It uses Git and Docker Compose to fetch main from GitHub, validate Compose
and install compose.yaml, ingest-pixiv.sh and itself from one commit.
For private repositories set `FULGORART_REPO=git@github.com:wani3327/fulgorart.git`
with a configured read-only deploy key or configure Git HTTPS credentials.

Keep host settings in compose.override.yaml. For example, to retain the full
CLI and the downloader group on hoshiyomi, use

```yaml
services:
  cli:
    image: jibago/fulgorart-cli:latest
  gdl:
    user: "1000:1003"
```

Back up customized compose.yaml before the first update. After moving local
settings into the override, use `./pull-scripts.sh --replace-compose` once if
the updater reports a difference. It records the installed Compose checksum
in .compose.sha256 to detect subsequent edits. Other managed scripts are
overwritten. The updater leaves config/, gdl/, the override and data untouched.

```sh
./pull-scripts.sh
docker compose --profile tools pull
docker compose up -d web
docker compose run --rm -T cli audit
docker compose run --rm -T cli audit --full
```

The importer and full CLI images include the native `audit` command. It opens SQLite read-only.

The quick audit checks active, completed assets against R2. It checks original
length and compares SHA-256 when available. The size_only count includes
objects without a usable full-object checksum. Both modes check thumbnails for
existence and nonzero length. Use --full to stream every original through SHA-256.
This incurs download traffic and writes no media files. Neither mode decodes media.
Use --workers 1 on a busy host. Run during a quiet period to avoid reports
from concurrent deletions. Exit codes are 0 for no detected issues, 1 for
object problems and 2 for incomplete checks or setup errors.
