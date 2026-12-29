# Personal Like-Crawler + Image Library (R2) — Specification

Date: 2026-04-04  
Owner: `wani3327`  
Status: Draft v0.1 (MVP-first)

## 1. Goal

Build a **private** application that:
1. Polls social services (initially: **Pixiv** and/or **Twitter/X**).
2. Collects posts the user **liked**.
3. Downloads original images and stores them in **Cloudflare R2**.
4. Runs **WD14** to generate danbooru-style tags.
5. Lets the user review and manually edit tags later.
6. Provides a web UI for browsing and search.

MVP focus: **reliable image grabbing + CLI orchestration + storage + tagging + browse UI**.

## 2. High-level Architecture

### 2.1 Components

- **Ingestor** (`crates/ingestor`, Rust)
  - Independent app.
  - Library responsibility: grab liked images from SNS and return them as bytes plus metadata.
  - Binary responsibility: save grabbed images into a caller-provided directory and exit.
  - Must not own R2 upload, DB persistence, or tag-job dispatch.

- **Tagger** (`crates/tagger`, Rust)
  - Reusable WD14 inference library.

- **CLI** (`crates/cli`, Rust)
  - `cli import` validates media and uploads it directly to R2.
  - `cli tag` claims pending images and saves predictions through a repository.
  - `cli tag --input` runs standalone inference and prints JSON Lines.
  - SQLite and authenticated HTTP repositories share the same contracts.

- **Web app**
  - Serves the optional Bearer-authenticated worker API under `/api/v1/worker`.
  - Serves pages for browsing images.
  - Filters by tags and sources.
  - Provides review/edit UI for tags and metadata.

### 2.2 Deployment assumptions

- Primary server: small VM.
- Object storage: Cloudflare R2 (S3-compatible).
- DB: SQLite for MVP.
- External schedulers start local or remote workers. SQLite stays on the web host.

## 3. Data Model (MVP)

### 3.1 Entities

#### `post`
A liked post/item from a source service.

Fields:
- `id` (pk)
- `source_type`
- `source_post_id`
- `source_post_url`
- `liked_at` (nullable)
- `author_name` (nullable)
- `author_id` (nullable)
- `raw_json` (nullable)
- `created_at`, `updated_at`

Constraint:
- Unique (`source_type`, `source_post_id`)

#### `image_asset`
Represents an uploaded image file.

Fields:
- `id` (pk)
- `post_id` (fk)
- `sha256`
- `s3_key_base`
- `upload_token`, `upload_expires_at` (nullable)
- `deleted_at` (nullable, set while in Trash)
- `width`, `height` (nullable)
- `file_size` (nullable)
- `content_type`
- `source_url` (nullable)
- `created_at`, `updated_at`

Constraint:
- Unique (`sha256`)

#### `post_media`
Tracks each adapter post's expected number of images and maps each position to
an asset. Multiple positions and posts can refer to the same content. Source
lookups retry partial posts independently of gallery attribution. Emptying Trash
sets the corresponding `image_id` references to NULL. These positions still
count toward completion and cannot be imported again.

#### `purged_legacy_post`
Keeps post IDs for purged media that predate position tracking, so a known
post can still be distinguished from an empty post after a failed import.

#### `pending_trash_delete`
Holds unreferenced R2 key bases in the same transaction that deletes the
assets. A key leaves this queue after both object deletions succeed.

#### `tag`
Normalized tag dictionary.

Fields:
- `id` (pk)
- `name`
- `category` (nullable)
- `created_at`

Constraint:
- Unique (`name`)

#### `image_tag`
Many-to-many association between `image_asset` and `tag`.

Fields:
- `image_id`
- `tag_id`
- `source` (`wd14` or `manual`)
- `score` (nullable)
- `created_at`

Constraint:
- Unique (`image_id`, `tag_id`)

### 3.2 Queue tables

#### `tag_job`
Fields:
- `id` (pk)
- `image_id` (fk -> `image_asset`)
- `status` (`uploading`, `uploaded`, `running`, `tagged`, `failed`)
- `claim_token`, `claim_expires_at` (nullable)
- `error` (nullable)
- `created_at`, `updated_at`

Behavior:
- The repository atomically claims batches and stores predictions with job status.
- Only one effective tag job should exist per image for the normal CLI flow.

## 4. Tagging (WD14)

### 4.1 Tag generation
- For each image, run WD14 and produce `(tag_name, score)` values.
- Apply thresholds:
  - `general_threshold` (default `0.35`)
  - `character_threshold` (default `0.75`)

### 4.2 Storage rules
- Store WD14 tags with `source = wd14` and `score = predicted_score`.
- Store manual tags with `source = manual` and `score = NULL`.

### 4.3 Tagger interface
- Tagger input may be:
  - local file path
  - public URL
  - `r2://` object key
- Tagger output is one JSON object per processed input.
- Standalone predictions leave the database unchanged.

## 5. Web UI (MVP)

### 5.1 Pages
1. **Gallery**
   - paginated image list
   - include / exclude tag filters
2. **Image detail**
   - full image view
   - metadata display
   - add/remove manual tags

### 5.2 Search semantics
- AND semantics for included tags.
- NOT semantics for excluded tags.

## 6. Image grabbing and CLI flow

### 6.1 Source support strategy
Because Twitter/X and Pixiv APIs can be restricted, image grabbing should be adapter-based.

- `SourceAdapter` trait:
  - fetch liked posts
  - download original images

### 6.2 End-to-end flow
1. Each importer reads files on its own machine or receives bytes from an adapter.
2. It hashes each original and checks for completed duplicates before decoding.
3. After validation and preview generation it claims the SHA-256 in SQLite.
4. The owner uploads directly to R2, using signed transfers on remote workers.
5. Completion queues images. Videos support manual tagging only.
6. A separate `cli tag` invocation claims images, runs WD14 and saves predictions.
7. Uploads and tagging jobs use ten-minute leases renewed every two minutes.

### 6.3 Idempotency
- CLI workflow must be safe to run repeatedly.
- Reuse existing `post` rows.
- Existing `image_asset` rows keyed by `sha256` should be reused.
- Only the active owner can complete a claim. Repeating completion is safe.

### 6.4 Storage key format
Each upload attempt gets fresh keys under `{source_type}/{sha256}/{random_id}`.
The two objects end in `/original` and `/thumbnail`. Completed assets keep their keys.

## 7. Security & Privacy

- Require authentication for web UI in private deployments.
- Do not expose R2 credentials to clients.
- Keep worker credentials separate from browser authentication and use HTTPS outside loopback development.

## 8. Observability

- Structured logs for:
  - image grabbing
  - upload events
  - tagger job outcomes (local or cloud)
  - tagging result application

## 9. Rust implementation notes

- Runtime: `tokio`
- Web framework: `axum`
- DB: SQLite + `sqlx`
- R2: AWS SDK for Rust
- WD14:
  - ONNX Runtime via `ort`
  - input preprocessing: reduce oversized images → square pad → resize 448×448 → BGR float32 NHWC tensor

## 10. MVP milestones

### Milestone 1 — Storage + DB skeleton ✅
- Setup DB schema
- Implement R2 upload with metadata
- Add a CLI import path for local testing

### Milestone 2 — WD14 tagging pipeline ✅
- Support standalone predictions using `cli tag --input`
- Store tags + scores through CLI-owned orchestration

### Milestone 3 — Web gallery + detail pages
- Browse images
- Filter by tags
- Manual tag editing

### Milestone 4 — Source image-grabber + CLI orchestration
- Implement at least one source adapter end-to-end
- Run `fulgorart-ingestor` independently for local dumps
- Run import and tagging independently
- Keep repeated CLI runs idempotent enough for scheduled execution

## 11. Acceptance criteria

- `fulgorart-ingestor` can grab at least one source and save images to a directory.
- `fulgorart-cli import local` imports images, videos and mixed directories into R2 and SQLite. Videos have animated GIF previews and support manual tagging only.
- `fulgorart-cli tag --input` can tag provided local paths, URLs, and `r2://` keys.
- `fulgorart-cli tag` can apply returned WD14 tags and update tag-job status.
- Web UI can browse images and persist manual tag edits.
