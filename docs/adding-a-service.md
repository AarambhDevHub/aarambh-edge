# Adding a service

1. Write a service with `svc-kit`: `Identity` extractor for the trusted headers, `app()` for `/health` and tracing, `serve()` to bind.
2. Add an entry to `config/registry.json` (or `deploy/registry.compose.json` for Compose):

```json
{
  "name": "billing-svc",
  "lane": "api",
  "kind": "service",
  "prefix": "/api/billing",
  "auth": "required",
  "min_role": "Manager",
  "active": "blue",
  "blue": ["127.0.0.1:9104"],
  "green": [],
  "health_path": "/health",
  "timeout_ms": 3000,
  "retry": 1,
  "enabled": true
}
```

3. Restart the control plane, or edit members from the dashboard if the service already exists.
4. Check `/admin`: the health dot should turn green, then `curl -b jar http://127.0.0.1:8090/api/billing/...`.

For micro-frontends, use `"lane": "frontend"`, `"kind": "app"` and the prefix `/apps/<name>`. The app must serve `/apps/<name>/manifest.json`; its label, icon, description and `min_role` appear in the launcher.
