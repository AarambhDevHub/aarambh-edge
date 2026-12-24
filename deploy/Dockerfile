# syntax=docker/dockerfile:1.7
#
# One Dockerfile, one build, six small images. Pick the image with --target:
#
#   docker build -f deploy/Dockerfile --target edge-proxy -t aarambh-edge/edge-proxy .
#
# Targets: edge-proxy, edge-control, orders-svc, analytics-svc, users-svc, ui-stub

FROM rust:1-bookworm AS builder
# libz-ng-sys (pulled in by Pingora) builds zlib-ng with CMake.
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# The cache mounts keep the registry and target dir between builds. Only /out is kept in the layer.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --workspace \
 && mkdir /out \
 && for bin in edge-proxy edge-control orders-svc analytics-svc users-svc ui-stub; do cp "target/release/$bin" /out/; done

# curl is only here for the health checks that Compose runs.
FROM debian:bookworm-slim AS runtime
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home app \
 && mkdir -p /app/config /data \
 && chown app /data
USER app
WORKDIR /app

FROM runtime AS edge-proxy
COPY --from=builder /out/edge-proxy /usr/local/bin/edge-proxy
ENTRYPOINT ["edge-proxy"]

FROM runtime AS edge-control
COPY --from=builder /out/edge-control /usr/local/bin/edge-control
COPY config/registry.json /app/config/registry.json
ENTRYPOINT ["edge-control"]

FROM runtime AS orders-svc
COPY --from=builder /out/orders-svc /usr/local/bin/orders-svc
ENTRYPOINT ["orders-svc"]

FROM runtime AS analytics-svc
COPY --from=builder /out/analytics-svc /usr/local/bin/analytics-svc
ENTRYPOINT ["analytics-svc"]

FROM runtime AS users-svc
COPY --from=builder /out/users-svc /usr/local/bin/users-svc
ENTRYPOINT ["users-svc"]

FROM runtime AS ui-stub
COPY --from=builder /out/ui-stub /usr/local/bin/ui-stub
ENTRYPOINT ["ui-stub"]
