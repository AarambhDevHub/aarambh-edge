#!/usr/bin/env bash
# End-to-end test of the whole system, against real processes and real HTTP.
# It starts the stack with scripts/dev.sh, then checks every claim the project makes:
# lanes, login, roles, spoofed headers, CSRF, rate limiting, timeouts, failover,
# blue/green switches, running without the control plane, metrics.
#
# Usage: scripts/e2e.sh [--release]
set -uo pipefail
cd "$(dirname "$0")/.."

PROFILE=debug; DEV_ARGS=()
[ "${1:-}" = "--release" ] && { PROFILE=release; DEV_ARGS=(--release); }
BIN="target/$PROFILE"
export RUN_DIR=".run-e2e"
export JWT_SECRET="e2e-secret-e2e-secret-e2e-secret-1234"
export INTERNAL_TOKEN="e2e-internal-token-1234"
export DEMO_PASSWORD="aarambh123"
export MANIFEST_INTERVAL_SECS=1
export SYNC_INTERVAL_MS=300
export HEALTH_INTERVAL_MS=500
export RUST_LOG=warn

FE=http://127.0.0.1:8080; API=http://127.0.0.1:8090; CTL=http://127.0.0.1:9000
JARS=$(mktemp -d)
CSRF=(-H 'x-requested-with: aarambh-console')
PASS=0; FAILN=0; EXTRA_PIDS=()

ok()   { PASS=$((PASS + 1)); printf '  \033[32mPASS\033[0m %s\n' "$1"; }
bad()  { FAILN=$((FAILN + 1)); printf '  \033[31mFAIL\033[0m %s\n         expected: %s\n         got:      %s\n' "$1" "$2" "$3"; }
expect()   { [ "$2" = "$3" ] && ok "$1" || bad "$1" "$2" "$3"; }
contains() { case "$3" in *"$2"*) ok "$1" ;; *) bad "$1" "contains: $2" "$3" ;; esac; }
section()  { printf '\n\033[1m%s\033[0m\n' "$1"; }

code()  { curl -s -o /dev/null -w '%{http_code}' "$@"; }
body()  { curl -s "$@"; }
jget()  { python3 -c 'import sys,json
d=json.load(sys.stdin)
for k in sys.argv[1].split("."):
    d=d[int(k)] if k.isdigit() else d[k]
print(d)' "$1"; }

login() { # role email
  curl -s -o /dev/null -w '%{http_code}' -c "$JARS/$1" "${CSRF[@]}" -H 'content-type: application/json' \
    -d "{\"email\":\"$2\",\"password\":\"$DEMO_PASSWORD\"}" "$FE/api/login"
}

cleanup() {
  for pid in "${EXTRA_PIDS[@]:-}"; do [ -n "$pid" ] && kill "$pid" 2>/dev/null; done
  [ -n "${DEV_PID:-}" ] && kill -TERM "$DEV_PID" 2>/dev/null && wait "$DEV_PID" 2>/dev/null
  rm -rf "$JARS"
}
trap cleanup EXIT

mkdir -p "$RUN_DIR"
echo "==> starting the stack"
DEV_TIMEOUT=900 scripts/dev.sh "${DEV_ARGS[@]}" >"$RUN_DIR/dev.out" 2>&1 &
DEV_PID=$!

echo "==> waiting for the system to be ready"
ready=0
for _ in $(seq 1 120); do
  if [ "$(curl -s -o /dev/null -w '%{http_code}' $FE/healthz 2>/dev/null)" = 200 ] \
     && [ "$(code $API/healthz 2>/dev/null)" = 200 ] \
     && [ "$(login viewer viewer@aarambh.dev 2>/dev/null)" = 200 ] \
     && [ "$(body -b "$JARS/viewer" $FE/api/apps 2>/dev/null | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))' 2>/dev/null)" = 1 ]; then
    ready=1; break
  fi
  sleep 0.5
done
[ "$ready" = 1 ] || { echo "the system did not become ready; see $RUN_DIR/*.log"; exit 1; }
sleep 1

login admin admin@aarambh.dev >/dev/null
login manager manager@aarambh.dev >/dev/null
login viewer viewer@aarambh.dev >/dev/null

# ---------------------------------------------------------------------------
section "Frontend lane: shell, login redirect, roles"
expect "GET / serves the shell" 200 "$(code -H 'Accept: text/html' $FE/)"
expect "anonymous browser at /apps/orders/ is redirected to login" \
  "302 http://127.0.0.1:8080/login?next=/apps/orders/" "$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -H 'Accept: text/html' $FE/apps/orders/)"
expect "anonymous API-style request gets 401" 401 "$(code $FE/apps/orders/)"
expect "login without the CSRF header is refused" 403 \
  "$(code -X POST -H 'content-type: application/json' -d '{"email":"a","password":"b"}' $FE/api/login)"
expect "wrong password is 401" 401 \
  "$(code -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"email":"viewer@aarambh.dev","password":"nope"}' $FE/api/login)"
expect "/api/me knows the viewer" Viewer "$(body -b "$JARS/viewer" $FE/api/me | jget role)"
expect "viewer sees one app in the launcher" orders "$(body -b "$JARS/viewer" $FE/api/apps | jget 0.name)"
expect "manager sees two apps" 2 "$(body -b "$JARS/manager" $FE/api/apps | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))')"
expect "admin sees three apps" 3 "$(body -b "$JARS/admin" $FE/api/apps | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))')"
expect "viewer may open Orders" 200 "$(code -b "$JARS/viewer" $FE/apps/orders/)"
expect "viewer is sent to /forbidden for Analytics" \
  "302 http://127.0.0.1:8080/forbidden?app=analytics" "$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -b "$JARS/viewer" -H 'Accept: text/html' $FE/apps/analytics/)"
expect "viewer gets 403 for Analytics from a script" 403 "$(code -b "$JARS/viewer" $FE/apps/analytics/)"
expect "manager may open Analytics" 200 "$(code -b "$JARS/manager" $FE/apps/analytics/)"
expect "manager may not open Users" 403 "$(code -b "$JARS/manager" $FE/apps/users/)"
expect "admin may open Users" 200 "$(code -b "$JARS/admin" $FE/apps/users/)"
expect "deep links inside an app work" 200 "$(code -b "$JARS/viewer" $FE/apps/orders/orders/1002)"

section "Trust boundary: spoofed headers and the API lane"
page=$(body -b "$JARS/viewer" -H 'x-user-role: Admin' -H 'x-user-id: 1' $FE/apps/orders/)
contains "the forwarded identity is the cookie's, not the spoofed header" "<b>Viewer</b>" "$page"
expect "a spoofed role header does not unlock an admin API" 403 "$(code -b "$JARS/viewer" -H 'x-user-role: Admin' $API/api/users)"
expect "a forged cookie is rejected" 401 "$(code -b 'console_session=a.b.c' $API/api/orders)"

section "Lanes"
expect "frontend lane has no route to the orders API" 404 "$(code -b "$JARS/viewer" $FE/api/orders)"
contains "that 404 is JSON" "Unknown API route" "$(body -b "$JARS/viewer" $FE/api/orders)"
expect "api lane has no route to the apps" 404 "$(code -b "$JARS/viewer" $API/apps/orders/)"
contains "and names the lane" "api lane" "$(body -b "$JARS/viewer" $API/apps/orders/)"
expect "the api lane serves login too" 200 "$(code -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"email":"viewer@aarambh.dev","password":"aarambh123"}' $API/api/login)"

section "API lane: services, roles, CSRF"
expect "anonymous call is 401" 401 "$(code $API/api/orders)"
expect "viewer lists orders" 5 "$(body -b "$JARS/viewer" $API/api/orders | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))')"
expect "a filter reaches the service" 2 "$(body -b "$JARS/viewer" "$API/api/orders?status=pending" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))')"
expect "order detail" "Standing desk" "$(body -b "$JARS/viewer" $API/api/orders/1001 | jget item)"
expect "unknown order is 404 from the service" 404 "$(code -b "$JARS/viewer" $API/api/orders/9999)"
expect "viewer may not read analytics" 403 "$(code -b "$JARS/viewer" $API/api/analytics/summary)"
expect "manager reads analytics" 200 "$(code -b "$JARS/manager" $API/api/analytics/summary)"
expect "manager may not list users" 403 "$(code -b "$JARS/manager" $API/api/users)"
expect "admin lists users" 3 "$(body -b "$JARS/admin" $API/api/users | python3 -c 'import sys,json; print(len(json.load(sys.stdin)))')"
NEW='{"customer":"Fig Co","item":"Chair","amount_cents":5000}'
expect "a write without the CSRF header is stopped at the edge" 403 \
  "$(code -b "$JARS/manager" -X POST -H 'content-type: application/json' -d "$NEW" $API/api/orders)"
contains "with the edge's message" "Missing CSRF header" \
  "$(body -b "$JARS/manager" -X POST -H 'content-type: application/json' -d "$NEW" $API/api/orders)"
expect "a viewer's write passes the edge but the service refuses it" 403 \
  "$(code -b "$JARS/viewer" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d "$NEW" $API/api/orders)"
expect "a manager creates an order" 201 \
  "$(code -b "$JARS/manager" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d "$NEW" $API/api/orders)"
contains "responses say who served them" "orders-svc/blue/orders-svc-blue" \
  "$(curl -s -D - -o /dev/null -b "$JARS/viewer" $API/api/orders | tr -d '\r' | grep -i '^x-served-by')"
contains "every response carries a request id" "x-request-id" "$(curl -s -D - -o /dev/null $API/api/orders | tr -d '\r' | tr 'A-Z' 'a-z')"

section "Admin API and dashboard"
expect "the dashboard page loads" 200 "$(code $CTL/admin)"
expect "admin endpoints refuse a viewer" 403 "$(code -b "$JARS/viewer" $CTL/admin/api/services)"
expect "admin endpoints refuse anonymous callers" 401 "$(code $CTL/admin/api/services)"
expect "internal endpoints refuse a missing token" 401 "$(code "$CTL/internal/routes?lane=api")"
expect "the overview lists all seven services" 7 "$(body -b "$JARS/admin" $CTL/admin/api/services | jget services | python3 -c 'import sys,ast; print(len(ast.literal_eval(sys.stdin.read())))')"
overview=$(body -b "$JARS/admin" $CTL/admin/api/services)
contains "both proxies reported in" "proxy-api" "$overview"
contains "and the frontend one" "proxy-frontend" "$overview"

section "Disable and enable a service live"
expect "disable users-svc" 200 "$(code -b "$JARS/admin" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"enabled":false}' $CTL/admin/api/services/users-svc/enabled)"
got=000; for _ in $(seq 1 30); do got=$(code -b "$JARS/admin" $API/api/users); [ "$got" = 503 ] && break; sleep 0.2; done
expect "the proxy answers 503 within a few seconds, no restart" 503 "$got"
expect "enable users-svc again" 200 "$(code -b "$JARS/admin" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"enabled":true}' $CTL/admin/api/services/users-svc/enabled)"
got=000; for _ in $(seq 1 30); do got=$(code -b "$JARS/admin" $API/api/users); [ "$got" = 200 ] && break; sleep 0.2; done
expect "and traffic flows again" 200 "$got"

section "Blue/green: switch the active slot with live traffic"
served() { curl -s -D - -o /dev/null -b "$JARS/viewer" $API/api/orders | tr -d '\r' | grep -i '^x-served-by' | tr 'A-Z' 'a-z'; }
(
  for _ in $(seq 1 100); do code -b "$JARS/viewer" $API/api/orders; echo; sleep 0.05; done
) >"$JARS/bluegreen.codes" &
LOOP=$!
sleep 1
expect "starts on blue" blue "$(served | cut -d/ -f2)"
expect "switch orders-svc to green" green "$(body -b "$JARS/admin" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"slot":"green"}' $CTL/admin/api/services/orders-svc/slot | jget active)"
got=""; for _ in $(seq 1 40); do got=$(served | cut -d/ -f2); [ "$got" = green ] && break; sleep 0.2; done
expect "new requests reach green within a moment" green "$got"
wait $LOOP
bad_codes=$(grep -v '^200$' "$JARS/bluegreen.codes" | grep -c . || true)
expect "no request failed during the switch" 0 "$bad_codes"
expect "switch back to blue" blue "$(body -b "$JARS/admin" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"slot":"blue"}' $CTL/admin/api/services/orders-svc/slot | jget active)"
code -b "$JARS/admin" -X PUT "${CSRF[@]}" -H 'content-type: application/json' -d '{"members":[]}' $CTL/admin/api/services/orders-svc/pool/green >/dev/null
expect "an empty slot cannot be switched to" 400 \
  "$(code -b "$JARS/admin" -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"slot":"green"}' $CTL/admin/api/services/orders-svc/slot)"
expect "the active slot cannot be emptied" 400 \
  "$(code -b "$JARS/admin" -X PUT "${CSRF[@]}" -H 'content-type: application/json' -d '{"members":[]}' $CTL/admin/api/services/orders-svc/pool/blue)"
code -b "$JARS/admin" -X PUT "${CSRF[@]}" -H 'content-type: application/json' -d '{"members":["127.0.0.1:9201"]}' $CTL/admin/api/services/orders-svc/pool/green >/dev/null
sleep 1.5

section "Load balancing and failover"
env PORT=9111 SLOT=blue INSTANCE=orders-svc-blue2 BIND=127.0.0.1 "$BIN/orders-svc" >"$RUN_DIR/orders-blue2.log" 2>&1 &
EXTRA_PIDS+=($!); BLUE2=$!
sleep 0.5
expect "add a second blue member" 200 "$(code -b "$JARS/admin" -X PUT "${CSRF[@]}" -H 'content-type: application/json' -d '{"members":["127.0.0.1:9101","127.0.0.1:9111"]}' $CTL/admin/api/services/orders-svc/pool/blue)"
sleep 2
seen=$(for _ in $(seq 1 20); do served | cut -d/ -f3; done | sort -u | tr '\n' ' ')
contains "round robin reaches the first member" orders-svc-blue "$seen"
contains "and the second member" orders-svc-blue2 "$seen"

(
  for _ in $(seq 1 120); do code -b "$JARS/viewer" $API/api/orders; echo; sleep 0.05; done
) >"$JARS/failover.codes" &
LOOP=$!
sleep 1.5
kill -9 $BLUE2 2>/dev/null
wait $LOOP
total=$(grep -c . "$JARS/failover.codes"); failed=$(grep -v '^200$' "$JARS/failover.codes" | grep -c . || true)
echo "         ($total requests while one member was killed, $failed not 200)"
[ "$failed" -le 2 ] && ok "killing a member costs at most a couple of requests (retry on the other member)" || bad "failover" "<= 2 failures" "$failed failures"
sleep 3
seen=$(for _ in $(seq 1 12); do served | cut -d/ -f3; done | sort -u | tr '\n' ' ')
expect "afterwards only the survivor serves" "orders-svc-blue " "$seen"
env PORT=9111 SLOT=blue INSTANCE=orders-svc-blue2 BIND=127.0.0.1 "$BIN/orders-svc" >>"$RUN_DIR/orders-blue2.log" 2>&1 &
EXTRA_PIDS+=($!)
sleep 3
seen=$(for _ in $(seq 1 12); do served | cut -d/ -f3; done | sort -u | tr '\n' ' ')
contains "the restarted member rejoins the pool" orders-svc-blue2 "$seen"
code -b "$JARS/admin" -X PUT "${CSRF[@]}" -H 'content-type: application/json' -d '{"members":["127.0.0.1:9101"]}' $CTL/admin/api/services/orders-svc/pool/blue >/dev/null
for pid in "${EXTRA_PIDS[@]}"; do kill "$pid" 2>/dev/null; done; EXTRA_PIDS=()
sleep 1.5

section "Timeouts"
expect "a fast request passes" 200 "$(code -b "$JARS/viewer" "$API/api/orders/slow?ms=100")"
t0=$(date +%s.%N)
got=$(code -b "$JARS/viewer" "$API/api/orders/slow?ms=8000")
elapsed=$(python3 -c "print(round($(date +%s.%N) - $t0, 1))")
expect "a request slower than the route timeout is a 504" 504 "$got"
python3 -c "import sys; sys.exit(0 if 2.5 <= $elapsed <= 4.5 else 1)" && ok "and it was cut off after about three seconds ($elapsed s)" || bad "timeout duration" "2.5-4.5 s" "$elapsed s"

section "Rate limiting"
"$BIN/edge-proxy" --lane api --listen 127.0.0.1:8091 --instance proxy-limited --rate-limit-max 20 --rate-limit-window-secs 10 \
  --control-url $CTL >"$RUN_DIR/proxy-limited.log" 2>&1 &
EXTRA_PIDS+=($!)
sleep 2
codes=$(for _ in $(seq 1 40); do code http://127.0.0.1:8091/api/me; echo; done | sort | uniq -c | tr -s ' ' | tr '\n' ' ')
echo "         ($codes)"
limited=$(for _ in $(seq 1 5); do code http://127.0.0.1:8091/api/me; echo; done | grep -c 429 || true)
[ "$limited" -ge 4 ] && ok "after the limit, requests get 429" || bad "rate limit" ">= 4 of 5 are 429" "$limited"
contains "with a retry-after header" "retry-after: 10" "$(curl -s -D - -o /dev/null http://127.0.0.1:8091/api/me | tr -d '\r' | tr 'A-Z' 'a-z')"
expect "the health endpoint is exempt" 200 "$(code http://127.0.0.1:8091/healthz)"

section "CORS (the browser pages on :8080 read data from :8090)"
ORIGIN="http://127.0.0.1:8080"
hdrs=$(curl -s -D - -o /dev/null -b "$JARS/viewer" -H "Origin: $ORIGIN" $API/api/orders)
contains "an allowed origin is echoed back" "access-control-allow-origin: $ORIGIN" "$(echo "$hdrs" | tr 'A-Z' 'a-z')"
contains "credentials are allowed" "access-control-allow-credentials: true" "$(echo "$hdrs" | tr 'A-Z' 'a-z')"
hdrs=$(curl -s -D - -o /dev/null -b "$JARS/viewer" -H "Origin: http://evil.example" $API/api/orders)
case "$(echo "$hdrs" | tr 'A-Z' 'a-z')" in *access-control-allow-origin*) bad "an unknown origin gets no CORS headers" "none" "$hdrs" ;; *) ok "an unknown origin gets no CORS headers" ;; esac
hdrs=$(curl -s -D - -o /dev/null -H "Origin: $ORIGIN" $API/api/orders)
contains "a 401 is still readable by the page" "access-control-allow-origin: $ORIGIN" "$(echo "$hdrs" | tr 'A-Z' 'a-z')"
expect "preflight from an allowed origin is 204 without a cookie" 204 \
  "$(code -X OPTIONS -H "Origin: $ORIGIN" -H 'Access-Control-Request-Method: POST' $API/api/orders)"
expect "preflight from an unknown origin is not answered" 401 \
  "$(code -X OPTIONS -H 'Origin: http://evil.example' -H 'Access-Control-Request-Method: POST' $API/api/orders)"

section "Metrics"
expect "metrics refuse a missing token" 401 "$(code $API/__edge/metrics)"
metrics=$(body -H "x-internal-token: $INTERNAL_TOKEN" $API/__edge/metrics)
contains "request counters by route and status" 'edge_requests_total{lane="api",route="orders-svc",status="200"}' "$metrics"
contains "gateway 504s are counted" 'status="504"' "$metrics"
contains "backend health gauges" 'edge_backend_up{lane="api",service="orders-svc",addr="127.0.0.1:9101"} 1' "$metrics"
contains "latency histogram" "edge_request_duration_seconds_bucket" "$metrics"

section "The control plane goes down"
CTL_PID=$(cat "$RUN_DIR/control.pid"); kill -TERM -- "-$CTL_PID" 2>/dev/null || kill -TERM "$CTL_PID"
sleep 1.5
expect "services keep working with the last route table and local JWT checks" 200 "$(code -b "$JARS/viewer" $API/api/orders)"
expect "the frontend lane keeps serving apps" 200 "$(code -b "$JARS/viewer" $FE/apps/orders/)"
got=$(code -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"email":"viewer@aarambh.dev","password":"aarambh123"}' $FE/api/login)
case "$got" in 502|503) ok "login fails cleanly while the control plane is away ($got)" ;; *) bad "login while control is down" "502 or 503" "$got" ;; esac
env BIND=127.0.0.1:9000 CONTROL_ADDR=127.0.0.1:9000 "$BIN/edge-control" >"$RUN_DIR/control2.log" 2>&1 &
EXTRA_PIDS+=($!)
got=000; for _ in $(seq 1 40); do got=$(code -X POST "${CSRF[@]}" -H 'content-type: application/json' -d '{"email":"viewer@aarambh.dev","password":"aarambh123"}' $FE/api/login); [ "$got" = 200 ] && break; sleep 0.5; done
expect "when it returns, login works again without restarting the proxies" 200 "$got"

echo
if [ "$FAILN" = 0 ]; then printf '\033[32mAll %d checks passed.\033[0m\n' "$PASS"; else printf '\033[31m%d failed, %d passed.\033[0m\n' "$FAILN" "$PASS"; fi
exit $((FAILN > 0))
