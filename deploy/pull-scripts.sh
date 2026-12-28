#!/usr/bin/env bash
# Update only the managed host scripts, leaving local settings untouched.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
image="jibago/fulgorart-manage:latest"
docker pull "$image"
stage=$(mktemp -d .scripts.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
docker run --rm --network none --entrypoint tar "$image" -C /host -cf - . |
  tar -xf - -C "$stage"
for script in "$stage"/*; do
    test -f "$script"
    chmod 750 "$script"
    mv -fT "$script" "./${script##*/}"
done
