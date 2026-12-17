#!/usr/bin/env bash
# Pull new Pixiv bookmarks into fulgorart, end to end:
#   1. download: gallery-dl (fulgorart-gdl) fetches new bookmarks with a
#      metadata sidecar per file, stopping after GDL_ABORT_AFTER files in a
#      row that the archive says are already downloaded (bookmarks come newest
#      first, so a routine run touches only the newest few)
#   2. import:   `cli gallery-dl --remove-imported` stores each file (dedup,
#      R2 upload, tag job) and removes it from staging; problem files stay
#   3. tag:      `cli remote-tagger` tags whatever is queued
# Run from the compose directory (or anywhere: it cd's next to itself).
# The CLI resolves config/config.toml and environment overrides for both stages.
set -uo pipefail
cd "$(dirname "$(readlink -f "$0")")" || exit 1

# one run at a time (e.g. a timer firing while a manual run is going)
exec 9>"${TMPDIR:-/tmp}/fulgorart-ingest.lock" || exit 1
flock -n 9 || { echo "another ingest is already running"; exit 0; }

mkdir -p gdl/state gdl/staging gdl/cache || exit 1
if [[ -f config/config.toml ]]; then
  settings=$(docker compose run --rm -T cli pixiv-config) || exit 1
  mapfile -t fields <<< "$settings"
  [[ ${#fields[@]} == 3 ]] || { echo "Unexpected pixiv-config output" >&2; exit 1; }
  PIXIV_BOOKMARKS_URL=${fields[0]}
  ARCHIVE=${fields[1]}
  ABORT_AFTER=${fields[2]}
  import_args=()
else
  # Legacy hosts still using the old Compose file.
  [ -f ingest.env ] && . ./ingest.env
  : "${PIXIV_BOOKMARKS_URL:?set PIXIV_BOOKMARKS_URL}"
  ARCHIVE="${GDL_ARCHIVE:-pixiv.arc}"
  ABORT_AFTER="${GDL_ABORT_AFTER:-20}"
  import_args=(--concurrency "${GDL_CONCURRENCY:-1}")
fi
status=0
step() { echo "== $1 $(date -u +%FT%TZ)"; }

step download
docker compose run --rm -T gdl \
  --download-archive "/state/$ARCHIVE" -A "$ABORT_AFTER" --write-metadata \
  -D /staging "$PIXIV_BOOKMARKS_URL" \
  || { echo "gallery-dl exited $?; importing what was downloaded"; status=1; }

step import
docker compose run --rm -T cli gallery-dl "${import_args[@]}" --remove-imported /staging \
  || { echo "some files were not imported; they are still in gdl/staging"; status=1; }

step tag
docker compose run --rm -T cli remote-tagger || status=1

step "done (status $status)"
exit "$status"
