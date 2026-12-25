#!/bin/sh
# Queue workers are ephemeral. Only the worker API client uses the proxy.
set -eu
if [ "$#" -eq 0 ]; then set -- tag; fi
for arg do
    case "$arg" in
        --input|--input=*|-h|--help) exec fulgorart-cli "$@" ;;
    esac
done

: "${TS_AUTHKEY_FILE:?Mount the Tailscale auth key as a file}"
: "${FULGORART_WORKER_TOKEN:?Set the worker bearer token}"
: "${FULGORART_DB_ENDPOINT:?Set the worker HTTPS origin}"
case "$FULGORART_DB_ENDPOINT" in
    https://*) ;;
    *) echo "Worker endpoint requires HTTPS" >&2; exit 1 ;;
esac

# Do not pass the bearer token to Tailscale or put credentials on argv.
token=$FULGORART_WORKER_TOKEN
unset FULGORART_WORKER_TOKEN
runtime=$(mktemp -d)
socket=$runtime/tailscaled.sock
child=
daemon=
cleanup() {
    trap - TERM INT
    for pid in "$child" "$daemon"; do
        if [ -n "$pid" ]; then
            kill -TERM "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    rm -f "$socket"
    rmdir "$runtime" || true
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT

tailscaled --tun=userspace-networking --state=mem: --socket="$socket" \
    --socks5-server=127.0.0.1:1055 &
daemon=$!
remaining=30
while [ ! -S "$socket" ]; do
    if ! kill -0 "$daemon" 2>/dev/null || [ "$remaining" -eq 0 ]; then
        echo "Tailscale daemon unavailable" >&2
        exit 1
    fi
    sleep 1
    remaining=$((remaining - 1))
done

tailscale --socket="$socket" up --timeout=60s --auth-key="file:$TS_AUTHKEY_FILE" \
    --advertise-tags="${TS_TAG:-tag:fulgorart-worker}" --accept-dns=false --shields-up &
child=$!
wait "$child"
child=
if ! tailscale --socket="$socket" status --json |
    grep -Eq '"BackendState"[[:space:]]*:[[:space:]]*"Running"'; then
    echo "Tailscale node is offline" >&2
    exit 1
fi

unset TS_AUTHKEY_FILE
export FULGORART_DB_BACKEND=remote
export FULGORART_WORKER_PROXY=socks5h://127.0.0.1:1055
export FULGORART_WORKER_TOKEN="$token"
fulgorart-cli "$@" &
child=$!
status=0
wait "$child" || status=$?
child=
exit "$status"
