#!/usr/bin/env bash
# Zero-downtime proxy upgrade, the Pingora way.
#
#   1. old proxy serves traffic
#   2. start a new binary with --upgrade: it asks the old one for its listening sockets
#   3. send SIGQUIT to the old one: it stops accepting, finishes in-flight requests, exits
#
# While this happens a request loop runs against the proxy. The expected result is 0 failures.
set -euo pipefail
cd "$(dirname "$0")/.."

RUN_DIR="${RUN_DIR:-.run-upgrade}"
BIN="target/debug"
[ -x "$BIN/edge-proxy" ] || cargo build --workspace
mkdir -p "$RUN_DIR"
rm -f /tmp/edge-proxy-api*.sock /tmp/edge-proxy-api.pid

export JWT_SECRET="${JWT_SECRET:-dev-only-secret-change-me-0123456789abcdef}"
export INTERNAL_TOKEN="${INTERNAL_TOKEN:-dev-internal-token-1234}"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; pkill -f "edge-proxy --lane api" 2>/dev/null || true; }
trap cleanup EXIT INT TERM

start() { local name=$1; shift; "$@" >"$RUN_DIR/$name.log" 2>&1 & PIDS+=("$!"); }

start control env REGISTRY_SEED=config/registry.json MANIFEST_INTERVAL_SECS=2 "$BIN/edge-control"
for s in orders-svc:9101 analytics-svc:9102 users-svc:9103; do
  start "${s%%:*}" env PORT="${s##*:}" INSTANCE="${s%%:*}" "$BIN/${s%%:*}"
done
sleep 1
"$BIN/edge-proxy" --lane api --listen 127.0.0.1:8090 --instance proxy-v1 >"$RUN_DIR/proxy-v1.log" 2>&1 &
OLD=$!; PIDS+=("$OLD")
for _ in $(seq 1 20); do curl -fs http://127.0.0.1:8090/healthz >/dev/null 2>&1 && break; sleep 0.5; done
echo "old proxy pid $OLD is serving"

( ok=0; bad=0
  for _ in $(seq 1 300); do
    if [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8090/healthz)" = 200 ]; then ok=$((ok+1)); else bad=$((bad+1)); fi
    sleep 0.02
  done
  echo "$ok $bad" >"$RUN_DIR/result" ) &
LOOP=$!

sleep 1
"$BIN/edge-proxy" --lane api --listen 127.0.0.1:8090 --instance proxy-v2 --upgrade >"$RUN_DIR/proxy-v2.log" 2>&1 &
NEW=$!; PIDS+=("$NEW")
sleep 2
echo "new proxy pid $NEW started; telling the old one to quit gracefully"
kill -QUIT "$OLD"
wait "$LOOP"
read -r ok bad <"$RUN_DIR/result"
echo "requests ok=$ok failed=$bad"
[ "$bad" = 0 ] && echo "PASS: no request was dropped during the upgrade" || { echo "FAIL"; exit 1; }
