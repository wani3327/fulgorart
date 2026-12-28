#!/usr/bin/env bash
# Install a consistent set of files from one GitHub revision.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
umask 077
repo=${FULGORART_REPO:-https://github.com/wani3327/fulgorart.git}
stage=$(mktemp -d .scripts.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
git clone --quiet --depth 1 --filter=blob:none --no-checkout --branch main -- "$repo" "$stage/repo"
files=(compose.yaml audit.py ingest-pixiv.sh pull-scripts.sh)
git -C "$stage/repo" checkout -q HEAD -- "${files[@]/#/deploy/}"
src=$stage/repo/deploy
for file in "${files[@]}"; do
    [[ -f "$src/$file" && ! -L "$src/$file" ]] || exit 1
done
bash -n "$src/ingest-pixiv.sh"
bash -n "$src/pull-scripts.sh"
if [[ -f compose.yaml ]] && ! cmp -s compose.yaml "$src/compose.yaml" &&
   ! sha256sum --check --status .compose.sha256 2>/dev/null &&
   [[ ${1:-} != --replace-compose ]]; then
    echo 'Local compose.yaml differs. Move local settings to compose.override.yaml and rerun with --replace-compose.' >&2
    exit 1
fi
compose=(-f "$src/compose.yaml")
if [[ -f compose.override.yaml ]]; then compose+=(-f compose.override.yaml); fi
docker compose --project-directory "$PWD" "${compose[@]}" --profile tools config --quiet
chmod 750 "$src"/*.sh
for file in "${files[@]}"; do
    mv -fT "$src/$file" "$file"
done
sha256sum compose.yaml > "$stage/checksum"
mv -fT "$stage/checksum" .compose.sha256
echo "Installed $(git -C "$stage/repo" rev-parse --short HEAD)"
