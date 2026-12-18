# Lanes and blue/green

## Lanes

A lane is a set of routes served by one proxy process.

| Lane | Port (dev) | Serves |
|---|---|---|
| `frontend` | 8080 | the shell at `/`, apps at `/apps/<name>`, plus `/api/login`, `/api/logout`, `/api/me`, `/api/apps` |
| `api` | 8090 | `/api/<service>` plus login, logout and me |

Start a lane with `edge-proxy --lane frontend --listen 0.0.0.0:8080`. Running only one lane is fine, and you can disable a single service from the dashboard.

## Blue/green slots

Every service has two member lists, `blue` and `green`, and an `active` slot. Only the active slot receives traffic.

1. Start the new version on the idle slot's addresses.
2. Wait for its health dots to turn green in `/admin`.
3. Press **Switch**. The control plane bumps the registry version, proxies pick up the new table within a second and the pool is swapped.
4. Roll back by switching again.

Rules enforced by the control plane: you cannot switch to an empty slot, and you cannot empty the active slot. The e2e suite switches slots under load and expects zero failed requests.

Via the API (admin cookie and CSRF header required):

```bash
curl -b jar -H 'x-requested-with: aarambh-console' -H 'content-type: application/json' \
  -d '{"slot":"green"}' http://127.0.0.1:9000/admin/api/services/orders-svc/slot
```
