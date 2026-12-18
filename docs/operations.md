# Operations

## Graceful proxy upgrade

Pingora hands its listening sockets to a new process:

```bash
edge-proxy --lane api --listen 0.0.0.0:8090 --upgrade &   # new binary
kill -QUIT <old-pid>                                      # old one drains and exits
```

`scripts/upgrade-demo.sh` does this under a 300-request loop. Expected: 0 failures. Requires the same `--lane` (the socket path is per lane).

## Metrics and status

`GET /__edge/metrics` (Prometheus text) and `GET /__edge/status` need the `x-internal-token` header.

## Secrets

`JWT_SECRET` (32+ characters) and `INTERNAL_TOKEN` (16+) are required. Compose refuses to start without them. Never use the dev defaults in `dev.sh` anywhere else.

## Persistence

Set `REGISTRY_FILE` and admin changes (slot switches, enable/disable, member edits) survive restarts. Compose mounts a volume for this.
