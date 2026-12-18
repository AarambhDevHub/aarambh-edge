# Architecture

## Two planes

**Data plane: `edge-proxy` (Pingora).** Hot path only. It never talks to a database and never needs the control plane to answer a request.

**Control plane: `edge-control` (Axum).** Cold path. It holds the registry, authenticates users, builds one route table per lane and accepts health reports.

## Request lifecycle (proxy hooks)

1. `request_filter`: built-ins (`/healthz`, `/__edge/metrics`, `/__edge/status`), per-IP rate limit, route lookup (longest prefix wins), JWT cookie verification, role check, CSRF check on unsafe methods. Browser navigations get a redirect to `/login?next=` or `/forbidden`; everything else gets JSON.
2. `upstream_peer`: round-robin over healthy members of the active slot of the route's pool.
3. `upstream_request_filter`: strips every client-supplied `x-user-*`, `x-internal-token`, `x-request-id` and `x-forwarded-*` header, then sets the verified identity. **Services trust only these headers, and only because the proxy is their sole caller.**
4. `fail_to_connect`: retries on another member within the route's retry budget.
5. `fail_to_proxy`: timeout becomes 504, upstream error becomes 502, no healthy member becomes 503.
6. `logging`: one access log line and the metrics counters.

## Route table sync

The proxy polls `GET /internal/routes?lane=<lane>` with `If-None-Match`. A `304` costs almost nothing. A new table is built into pools (unchanged pools are reused), then swapped in with `ArcSwap`. In-flight requests keep the old table until they finish. Health results flow back with `POST /internal/health`. Both internal endpoints require `INTERNAL_TOKEN`, compared in constant time.

## Control plane outage

Proxies keep the last good table, keep health-checking and keep serving. Admin changes pause until it returns. Sessions keep working because the JWT is verified in the proxy, not in the control plane.

## Trust boundary

| Input | Treatment |
|---|---|
| Cookie `console_session` | Verified with HS256 and the shared `JWT_SECRET` |
| `x-user-*` from the client | Always stripped |
| `x-user-*` to a service | Set only by the proxy from a verified token |
| Unsafe method on an authenticated route | Needs `x-requested-with: aarambh-console` |
