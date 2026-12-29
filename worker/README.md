# Desktop tagging

Run this worker on the PC that has the GPU. It makes one pass and exits. The gallery and existing WD14 workflow keep working while the PC is off.

## Storage and authentication

| Location | Contents | Configuration |
|---|---|---|
| Web server | Existing SQLite gallery, accepted tags, pending suggestions, rejections and reference IDs | `database.path` shared by web and CLI |
| Desktop | Two ONNX exports and metadata, about 1.37 GB in total | `worker/models/` |
| Desktop | Rebuildable SQLite feature cache and scan progress | `--cache data/features.db` |
| R2 | Existing originals and thumbnails | Existing server configuration |

Keep your current database path. For a **new** Compose installation set `database.path = "/data/fulgorart.db"` in `config/config.toml`. Both containers mount the same named volume at `/data`. Changing an existing path can open an empty gallery. Back up the SQLite database and update the web and CLI binaries together for migration 009. The migration runs on connect.

Set a nonempty `FULGORART_WEB_PASSWORD` in the server’s `config/secrets.env` to enable the worker API. This also enables Basic authentication for the gallery. Use any username and that password. Use HTTPS (for example Tailscale Serve), or a loopback tunnel. The worker requires the password, **no R2 keys and no direct access to the server DB**.

The server lists 100 images at a time. On a cache miss it signs an original for five minutes. The desktop downloads directly from R2, checks SHA-256 and discards the original after processing. The first full scan can transfer the entire collection. Plan for R2 reads and desktop bandwidth.

Each CCIP vector takes 3,072 bytes before SQLite overhead, about 293 MiB of raw vectors per 100,000 images on the PC. Only reference vectors and the current batch need to be in memory. The server stores small rows and indexes that grow with tag count. Check available disk after a sample backfill before scanning a large collection.

## Set up the desktop

Run commands from the repository root in a Python 3.11+ virtual environment. Set `FULGORART_PASSWORD` in the worker process environment to match the gallery. Keep it out of command history.

```sh
python -m pip install -r worker/requirements.txt
python -m pip install "onnxruntime-gpu[cuda,cudnn]>=1.21"
python worker/download.py
```

Use a current NVIDIA driver and an [ONNX Runtime GPU build](https://onnxruntime.ai/docs/execution-providers/CUDA-ExecutionProvider.html) compatible with your CUDA and cuDNN versions. For CPU use `onnxruntime` instead of `onnxruntime-gpu` and add `--device cpu`. The worker checks that the requested provider loaded. Metadata-only scans need just the first install command.

The downloader pins revisions and checks SHA-256 for [PixAI v1.0](https://huggingface.co/pixai-labs/pixai-tagger-v1.0) ([nocturna ONNX conversion](https://huggingface.co/nocturna/pixai-tagger-v1.0-onnx), Apache 2.0) and [CCIP CaFormer B36-24](https://huggingface.co/deepghs/ccip_onnx) (OpenRAIL). Review their terms before use. Weights stay outside Git and Docker.

## First scan

1. Copy `worker/aliases.example.json` to `worker/aliases.json` and extend it with your actual Pixiv tags. Keys under each category are canonical gallery names. Use underscores for spaces. Exact aliases match after Unicode NFKC normalization, case folding, stripping a leading hash and normalizing whitespace. Ambiguous aliases fail validation. Unmapped tags are ignored.
2. On the gallery, open a single-character illustration, enter a name like `character_(series)`, and choose **Register reference**. Repeat on diverse examples. Each reference confirms its name as a manual tag. To correct a wrong reference remove the tag and register the right name. Removing only the reference keeps its accepted tag.
3. Try a small run, substituting your gallery URL.

```sh
python worker/scan.py --url https://gallery.example --aliases worker/aliases.json --pixai --ccip --limit 20
```

4. Open **Review tags** on the gallery or on individual images. Agreeing sources share a decision. Accept confirms the tag. Reject or delete blocks future automatic re-addition until you manually add the tag. A withdrawn reference stops contributing on the next CCIP scan.
5. Repeat without `--limit` for the whole collection. Run again after imports, alias edits or reference changes. The worker walks the manifest to find changes. Its local progress and cached vectors avoid repeated inference for unchanged inputs. The limit counts changed or failed images. CCIP loads all registered references before applying the limit. After a server restore or cache loss, run with `--refresh` to replace stale results, including empty predictions.

Select any combination of these switches.

| Switch | Effect |
|---|---|
| `--aliases PATH` | Suggests mapped tags from Pixiv post metadata, including existing imports. Downloads no images on its own. Review per image because one post can have many pages. |
| `--pixai` | Uses the export's per-category thresholds. Adds general, copyright, style and meta tags directly, proposes characters for review, and leaves ratings to WD14. Each run replaces only the image's previous PixAI output. |
| `--ccip` | Caches embeddings, ranks registered references by cosine similarity, then tests the nearest with the matching CCIP distance model and its published threshold. Proposes at most one name and skips self-matching on registered images. |

CCIP is intended for single-character images. Group scenes, similar costumes and visually similar characters can lead to false matches. The displayed CCIP score is one minus the model distance. PixAI scores and CCIP similarities are on different scales. Neither is a calibrated probability. Confirmed tags feed gallery search immediately.

Run worker tests without downloading models using `python -m unittest discover -s worker`.
