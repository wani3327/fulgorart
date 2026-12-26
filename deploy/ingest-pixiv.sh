#!/usr/bin/env bash
# Pull new Pixiv bookmarks into fulgorart, end to end:
#   1. download: gallery-dl (fulgorart-gdl) fetches new bookmarks with a
#      metadata sidecar per file, stopping after ingest.pixiv.abort_after files in a
#      row that the archive says are already downloaded (bookmarks come newest
#      first, so a routine run touches only the newest few)
#   2. import:   `cli gallery-dl --remove-imported` stores each file (dedup,
#      R2 upload, tag job) and removes it from staging; problem files stay
#   3. tag:      `cli remote-tagger` tags whatever is queued
# Run from the compose directory (or anywhere: it cd's next to itself).
set -uo pipefail
cd "$(dirname "$(readlink -f "$0")")" || exit 1

# one run at a time (e.g. a timer firing while a manual run is going)
mkdir -p gdl/state/locks || exit 1
exec 9>gdl/state/locks/ingest.lock || exit 1
flock -n 9 || { echo "another ingest is already running"; exit 0; }

mkdir -p gdl/state gdl/staging gdl/cache || exit 1
status=0
step() { echo "== $1 $(date -u +%FT%TZ)"; }

step download
docker compose run --rm -T gdl pixiv 2>&1 | docker compose run --rm -T cli worker-log \
  || { echo "downloader or logger exited $?; importing what was downloaded"; status=1; }

step import
docker compose run --rm -T cli gallery-dl --remove-imported /staging \
  || { echo "some files were not imported; they are still in gdl/staging"; status=1; }

step tag
docker compose run --rm -T cli remote-tagger || status=1

step "done (status $status)"
exit "$status"
