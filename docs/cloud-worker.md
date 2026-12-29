# Scheduled tagging over Tailscale

Use the remote tagger image for a one-shot queue worker. The image runs
`crates/cli/tailscale-entrypoint.sh` with `tag` by default. The same entrypoint works on
any host with an outbound internet connection, the CLI and Tailscale binaries.

## Private networking

1. Enable the worker API on the web server with a strong random
   `FULGORART_WORKER_TOKEN`. Keep its backend on SQLite. Use a tailnet-only
   HTTPS origin with a valid certificate. Restrict the HTTP listener so only
   the TLS proxy can reach it. Have the proxy **replace** incoming
   `X-Forwarded-Proto` with `https`. Set `FULGORART_TRUSTED_PROXY` on web to
   the immediate peer IP seen by the web process, taking container networking
   into account. Check that direct connections and forged headers fail.
2. Authorize a dedicated tag such as `tag:fulgorart-worker` and restrict that
   tag to TCP 443 on the gallery node. Check for overlapping broader grants.
   Create a [reusable, ephemeral, tagged auth key](https://tailscale.com/kb/1085/auth-keys).
   Preapprove the key if device approval is required. Rotate it before expiry.
3. The entrypoint starts an [ephemeral node](https://tailscale.com/kb/1111/ephemeral-nodes)
   with in-memory state and [userspace networking](https://tailscale.com/kb/1112/userspace-networking).
   It passes a [file reference](https://tailscale.com/kb/1241/tailscale-up)
   to Tailscale, waits for the node to be running and sets
   `FULGORART_WORKER_PROXY=socks5h://127.0.0.1:1055`. Only API calls and their
   DNS lookups use this proxy. Allow direct HTTPS egress to R2 and connectivity
   to Tailscale. Leave global proxy variables unset.

## Cloud Run Job settings

Use a dedicated job service account. Grant it
[Secret Manager Secret Accessor](https://docs.cloud.google.com/run/docs/configuring/jobs/secrets)
on each of the two required secrets. Pin secret versions and update the job
when rotating them. Keep credentials out of image layers and command arguments.

| Job setting | Value |
| --- | --- |
| Container command | Leave empty to keep the entrypoint |
| Container arguments | `tag`, `--max-batches`, `5` as separate arguments |
| `FULGORART_DB_ENDPOINT` | `https://gallery.example.ts.net` (origin only) |
| `FULGORART_WORKER_TOKEN` | Secret environment variable matching web |
| Auth key secret | Mount as a read-only file at `/run/secrets/tailscale/key` |
| `TS_AUTHKEY_FILE` | `/run/secrets/tailscale/key` |
| `TS_TAG` | `tag:fulgorart-worker` by default |
| `TAGGER_BATCH_SIZE` | `20` by default, range 1 through 100 |

Start with one task and one worker. Size memory for WD14 and decoded images.
Set the task timeout above the measured duration of a full run. With these
settings a task handles up to 100 images. Omitting `--max-batches` drains the
queue. Workers get signed download URLs from the API and require no R2
credentials or database volume.

Before scheduling, run once with `tag --batch-size 1 --max-batches 1`.
Verify the image's tags and confirm a successful exit on an empty queue.
The entrypoint propagates the CLI status and stops the daemon on exit.
Termination forwards SIGTERM to the child. Interrupted work becomes claimable
after the ten-minute lease expires. Failed jobs stay failed for manual review.

## Cloud Scheduler

Use a separate scheduler service account with
[Cloud Run Invoker](https://docs.cloud.google.com/run/docs/execute/jobs)
on this job. Configure an [HTTP trigger](https://docs.cloud.google.com/run/docs/execute/jobs-on-schedule)
using OAuth with that account, method POST, an empty JSON object and this URL
with the project, job region and job name substituted.

```text
https://run.googleapis.com/v2/projects/PROJECT/locations/REGION/jobs/JOB:run
```

Choose a schedule and time zone explicitly, for example `0 * * * *` in UTC.
The trigger starts an execution. Monitor job completion separately, along with
failed and expired claims and the pending count. Pause the external trigger
before maintenance or rollback.
