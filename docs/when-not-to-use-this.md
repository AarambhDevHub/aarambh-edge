# When not to use this

This gateway is small on purpose, so you can read all of it. Reach for Envoy, nginx, Caddy or Traefik when you need:

- TLS termination, ACME, HTTP/3 out of the box
- A large plugin ecosystem, WAF rules, gRPC transcoding
- A highly available, battle-tested control plane (xDS, Kubernetes ingress)

Choose this approach when your rules are custom (like identity-aware micro-frontend routing), you want them in Rust and you value owning the whole path.
