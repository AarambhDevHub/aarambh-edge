# Aarambh Edge

A small API and micro-frontend gateway built on **Pingora** (data plane) and **Axum** (control plane).

> 🎥 **Video course:** [Build an API Gateway in Rust with Pingora & Axum (3-Hour Project)](https://youtu.be/1-0rTyt99uk)

[![GitHub](https://img.shields.io/badge/GitHub-AarambhDevHub-181717?logo=github)](https://github.com/AarambhDevHub)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/HDth6PfCnp)
[![LinkedIn](https://img.shields.io/badge/LinkedIn-Darshan%20Vichhi-0A66C2?logo=linkedin&logoColor=white)](https://www.linkedin.com/in/darshan-vichhi-rust-developer/)
[![Buy Me a Coffee](https://img.shields.io/badge/Support-Buy%20Me%20a%20Coffee-FFDD00?logo=buymeacoffee&logoColor=black)](https://buymeacoffee.com/aarambhdevhub)
[![Razorpay](https://img.shields.io/badge/Donate-Razorpay-0C2451?logo=razorpay&logoColor=white)](https://razorpay.me/@aarambhdevhub)

- **Pingora** proxies every request: routing, JWT checks, role checks, CSRF, rate limiting, load balancing, health checks, retries, timeouts.
- **Axum** owns the rules: login, the service registry, the route tables, an admin API and a dashboard.
- Proxies pull their route table from the control plane and swap it atomically. A control-plane outage never stops traffic.

```
 browser ──► edge-proxy (frontend lane :8080) ──► shell, /apps/orders, /apps/analytics, /apps/users
 curl/app ─► edge-proxy (api lane      :8090) ──► /api/orders, /api/analytics, /api/users
                     ▲  pulls routes (ETag), pushes health
                     └──────────── edge-control (:9000)  login · registry · admin API · /admin dashboard
```

One proxy process serves **one lane**: `--lane frontend` or `--lane api`. Each service can also have a `blue` and a `green` slot, and only one is live at a time.

## Versions

Rust 1.89+ (edition 2024). Pingora 0.9.1 (no TLS features, so no OpenSSL), Axum 0.8, tokio 1, tower-http 0.7, jsonwebtoken 12, argon2 0.6, reqwest 0.13, clap 4.

## Quick start

```bash
scripts/dev.sh              # builds and starts everything, Ctrl+C stops it all
```

| What | URL |
|---|---|
| Frontend lane | http://127.0.0.1:8080 |
| API lane | http://127.0.0.1:8090 |
| Admin dashboard | http://127.0.0.1:9000/admin |

Demo users (password `aarambh123`, dev only): `viewer@aarambh.dev`, `manager@aarambh.dev`, `admin@aarambh.dev`.

Flags: `--real-ui` (use your own UI processes), `--no-green`, `--release`.

```bash
curl -i -c jar -H 'content-type: application/json' \
  -d '{"email":"admin@aarambh.dev","password":"aarambh123"}' http://127.0.0.1:8090/api/login
curl -b jar http://127.0.0.1:8090/api/orders
```

### What the stub pages show

- `/login` has three buttons: sign in as Admin, Manager or Viewer.
- `/apps/orders`, `/apps/analytics` and `/apps/users` fetch real data from the backend services through the API lane (`:8090`) with your session cookie. The page shows which service instance answered.
- The browser pages live on `:8080` and the data on `:8090`, so the API proxy allows those origins with `CORS_ORIGINS` (exact match, never `*`, because cookies are sent).

## How it works

- **Data plane (`edge-proxy`)**: per-IP rate limit, longest-prefix route lookup on an `ArcSwap`-published route table, local JWT cookie verification (`console_session`), role check against `min_role`, CSRF header on unsafe methods, round-robin over healthy members of the active slot, retry on connect failure, and timeouts. Client-supplied `x-user-*`, `x-internal-token`, `x-request-id` and `x-forwarded-*` headers are stripped; only the verified identity headers reach the services.
- **Control plane (`edge-control`)**: validates and persists the registry, builds one route table per lane, serves `/api/login`, `/api/logout`, `/api/me` and `/api/apps`, refreshes app manifests, stores proxy health reports, and exposes the admin API (`/admin/api/*`) and dashboard (`/admin`). Admin changes are admin-only and CSRF-protected.
- **Route sync**: proxies poll `GET /internal/routes?lane=…` with `If-None-Match` (ETag/304), rebuild only changed pools, swap tables atomically, re-resolve DNS periodically, and report health to `POST /internal/health`. If the control plane is unreachable, the proxy keeps serving the last good table.
- **Blue/green**: every service has `blue` and `green` member lists and an `active` slot. Start the new version on the idle slot, verify health in `/admin`, then switch. Rules: cannot switch to an empty slot, and cannot empty the active slot.
- **Auth**: the control plane seeds three demo users with Argon2 password hashes and signs HS256 JWTs (`JWT_SECRET`, 32+ chars). Proxies only verify tokens. Internal endpoints use `INTERNAL_TOKEN` (16+ chars) compared in constant time.

## Checks

```bash
just check            # fmt, clippy -D warnings, all tests
just e2e              # 84 curl checks against a real running stack
just upgrade-demo     # zero-downtime proxy upgrade with a live request loop
```

## Containers

```bash
cp deploy/.env.example deploy/.env      # set JWT_SECRET and INTERNAL_TOKEN
just up                                 # or: docker compose -f deploy/docker-compose.yml --env-file deploy/.env up --build
```

Only the two proxy ports are published, plus the dashboard on localhost. Services and UIs are reachable only through the edge.

## Layout

| Path | Role |
|---|---|
| `edge-proxy/` | Pingora data plane |
| `edge-control/` | Axum control plane and dashboard |
| `crates/edge-types` | Wire types shared by every component |
| `crates/edge-jwt` | Token signing and verification |
| `crates/svc-kit` | Shared service scaffolding (identity extractor, health, tracing) |
| `services/*` | Demo backends and the UI stand-in |
| `config/registry.json` | Seed registry |
| `deploy/` | Dockerfile, Compose, env template |
| `docs/` | Architecture, lanes, adding a service, operations |

## Documentation

- [Architecture](docs/architecture.md)
- [Lanes and blue/green](docs/lanes-and-blue-green.md)
- [Adding a service](docs/adding-a-service.md)
- [Operations](docs/operations.md)
- [When not to use this](docs/when-not-to-use-this.md)

## Using it with the Leptos micro-frontends project

The cookie name (`console_session`), the CSRF header and the `/api/{login,logout,me,apps}` shapes are compatible with the Aarambh Console. Run the Leptos apps on ports 4100 to 4103 with `scripts/dev.sh --real-ui`. Rewiring the Console's own data layer to the new backend services is not done here.

## Honest limits

- Linux is the main target. Pingora on macOS and Windows is untested here.
- No TLS in the proxy: terminate TLS in front of it, or enable a Pingora TLS feature yourself.
- Registry state is a single JSON file on the control plane. There is no HA control plane.
- This is a teaching project. For production gateways with a rich plugin ecosystem, see `docs/when-not-to-use-this.md`.

## Connect & Support

- **GitHub:** https://github.com/AarambhDevHub
- **Discord:** https://discord.gg/HDth6PfCnp
- **LinkedIn:** https://www.linkedin.com/in/darshan-vichhi-rust-developer/
- **Support:** https://buymeacoffee.com/aarambhdevhub
- **Donate with Razorpay:** https://razorpay.me/@aarambhdevhub

## License

MIT
