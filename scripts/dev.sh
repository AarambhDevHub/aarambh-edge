#!/usr/bin/env bash
# Starts the whole Aarambh Edge system on this machine with one command:
#
#   control plane :9000   (dashboard at /admin)
#   proxy (frontend lane) :8080      proxy (api lane) :8090
#   ui stubs      :4100-4103  (or your real Leptos apps with --real-ui)
#   services      blue :9101-9103   green :9201-9203
#
# Ctrl+C stops everything (each process lives in its own process group).
#
# Usage: scripts/dev.sh [--real-ui] [--no-green] [--release]
set -uo pipefail
cd "$(dirname "$0")/.."

REAL_UI=0; GREEN=1; PROFILE=debug; CARGO_FLAGS=()
for arg in "$@"; do
  case "$arg" in
    --real-ui) REAL_UI=1 ;;
    --no-green) GREEN=0 ;;
    --release) PROFILE=release; CARGO_FLAGS=(--release) ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

# Development-only secrets. Real deployments must set their own (see deploy/.env.example).
export JWT_SECRET="${JWT_SECRET:-dev-only-secret-change-me-0123456789abcdef}"
export INTERNAL_TOKEN="${INTERNAL_TOKEN:-dev-internal-token-1234}"
export DEMO_PASSWORD="${DEMO_PASSWORD:-aarambh123}"
export MANIFEST_INTERVAL_SECS="${MANIFEST_INTERVAL_SECS:-2}"
export RUST_LOG="${RUST_LOG:-info}"

RUN_DIR="${RUN_DIR:-.run}"
BIN="target/$PROFILE"
mkdir -p "$RUN_DIR"
rm -f "$RUN_DIR"/*.pid

echo "==> building ($PROFILE)"
cargo build --workspace "${CARGO_FLAGS[@]}" || exit 1

# One job per process group, so Ctrl+C can stop each with all of its children.
set -m
PIDS=()

start() { # name cmd...
  local name="$1"; shift
  "$@" >"$RUN_DIR/$name.log" 2>&1 &
  local pid=$!
  echo "$pid" >"$RUN_DIR/$name.pid"
  PIDS+=("$pid")
  printf '    %-22s pid %s\n' "$name" "$pid"
}

cleanup() {
  trap - INT TERM EXIT
  echo; echo "==> stopping"
  for pid in "${PIDS[@]}"; do kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null; done
  sleep 1
  for pid in "${PIDS[@]}"; do kill -KILL -- "-$pid" 2>/dev/null || true; done
  rm -f "$RUN_DIR"/*.pid
  exit 0
}
trap cleanup INT TERM EXIT

echo "==> starting"
start control env BIND=127.0.0.1:9000 CONTROL_ADDR=127.0.0.1:9000 "$BIN/edge-control"

if [ "$REAL_UI" = 0 ]; then
  start ui-shell      "$BIN/ui-stub" shell --port 4100
  start ui-orders     "$BIN/ui-stub" app orders    --port 4101 --label Orders    --icon "📦" --min-role Viewer  --order 1 --description "Orders list and detail"
  start ui-analytics  "$BIN/ui-stub" app analytics --port 4102 --label Analytics --icon "📈" --min-role Manager --order 2 --description "Charts and live numbers"
  start ui-users      "$BIN/ui-stub" app users     --port 4103 --label Users     --icon "👥" --min-role Admin   --order 3 --description "Users and roles"
fi

for spec in orders-svc:9101 analytics-svc:9102 users-svc:9103; do
  svc="${spec%%:*}"; port="${spec##*:}"
  start "$svc-blue" env PORT="$port" SLOT=blue INSTANCE="$svc-blue" "$BIN/$svc"
  if [ "$GREEN" = 1 ]; then
    start "$svc-green" env PORT="$((port + 100))" SLOT=green INSTANCE="$svc-green" "$BIN/$svc"
  fi
done

start proxy-frontend "$BIN/edge-proxy" --lane frontend --listen 127.0.0.1:8080 --instance proxy-frontend
# The pages on :8080 read data from :8090 with the session cookie, so the API lane allows those origins.
start proxy-api      env CORS_ORIGINS="http://127.0.0.1:8080,http://localhost:8080" "$BIN/edge-proxy" --lane api --listen 127.0.0.1:8090 --instance proxy-api

cat <<EOF

  Aarambh Edge is running.

    Frontend lane   http://127.0.0.1:8080/       (login: admin@aarambh.dev / $DEMO_PASSWORD)
    API lane        http://127.0.0.1:8090/api/orders
    Admin dashboard http://127.0.0.1:9000/admin
    Metrics         curl -H "x-internal-token: $INTERNAL_TOKEN" http://127.0.0.1:8090/__edge/metrics
    Logs            $RUN_DIR/*.log

  Press Ctrl+C to stop everything.
EOF

# Wait until Ctrl+C. Bash only runs a trap between commands, so sleep in short slices
# (a long foreground `sleep` would delay the cleanup until it finished).
if [ -n "${DEV_TIMEOUT:-}" ]; then
  end=$((SECONDS + DEV_TIMEOUT))
  while [ "$SECONDS" -lt "$end" ]; do sleep 1; done
  exit 0
fi
while true; do sleep 1; done
