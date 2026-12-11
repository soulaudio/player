# syntax=docker/dockerfile:1
#
# soul-audio-server container image. Build from the REPOSITORY ROOT so the Rust build
# can see the whole cargo workspace:
#
#   docker build -f crates/soul-audio-server/Dockerfile -t soul-audio-server .
#
# Three stages: build the Vite admin UI, compile the server with that UI embedded
# (rust-embed bakes crates/soul-audio-server/admin-ui/dist at compile time), then copy
# just the binary into a slim runtime. The first two stages matter because a
# plain `cargo build` embeds whatever happens to be in admin-ui/dist, so here we
# guarantee a freshly built UI is present before the Rust build runs.

# 1. Build the admin UI.
FROM node:22-slim AS ui
WORKDIR /ui
# Install deps against just the manifests first, so edits to app source don't
# bust the npm layer.
COPY crates/soul-audio-server/admin-ui/package.json crates/soul-audio-server/admin-ui/package-lock.json ./
RUN npm ci
COPY crates/soul-audio-server/admin-ui/ ./
RUN npm run build

# 2. Build the server binary with the UI embedded.
#
# cargo-chef splits the build into a dependency-only layer and the source build,
# so a source-only change (the common case) reuses the cached dependency compile
# instead of recompiling the whole graph. Paired with the workflow's buildx
# type=gha cache, server-source edits stop paying for a cold dep rebuild.
#
# cargo-chef is pinned and `cargo install`ed on the existing pinned rust base
# (rather than pulling a separate cargo-chef base image) to keep the image's
# provenance to one trusted base; the install layer itself is cached.
FROM rust:1.93.1-slim-bookworm AS chef
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config git ca-certificates \
 && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /build

# Capture the dependency recipe from the manifests + Cargo.lock only.
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# Cook (compile) ONLY the dependencies from the recipe. This layer is keyed on
# the recipe, so it is reused until Cargo.lock / a manifest changes. rust-embed
# bakes crates/soul-audio-server/admin-ui/dist when the SERVER crate compiles in
# the final build below, so the UI is not needed here.
FROM chef AS build
COPY --from=planner /build/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json -p soul-audio-server
COPY . .
COPY --from=ui /ui/dist crates/soul-audio-server/admin-ui/dist
# --locked: build exactly the committed Cargo.lock (fails if it is stale).
RUN cargo build --release --locked -p soul-audio-server

# 3. Runtime: just the binary, a default config, and a non-root user.
FROM debian:bookworm-slim AS runtime
ARG VERSION=0.0.0
LABEL org.opencontainers.image.title="Soul Audio Server" \
      org.opencontainers.image.description="Soul Audio Server: a self-hostable remote source server with an embedded admin UI." \
      org.opencontainers.image.source="https://github.com/soulaudio/player" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}"
# Apply the base image's available security updates before installing the few
# runtime extras. `apt-get upgrade` is deliberate (hadolint DL3005): a published
# server image must ship the latest patched base packages, not whatever versions
# the bookworm-slim tag was last rebuilt with. Without this the image carries the
# fixable HIGH CVEs (libc, zlib, util-linux, pam, zstd) that the Trivy gate flags.
# hadolint ignore=DL3005
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends ca-certificates wget \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --create-home --home-dir /home/soul soul \
 && mkdir -p /data /music /etc/soul-audio-server \
 && chown -R soul:soul /data /music
COPY --from=build /build/target/release/soul-audio-server /usr/local/bin/soul-audio-server
COPY crates/soul-audio-server/packaging/docker-config.toml /etc/soul-audio-server/config.toml
USER soul
WORKDIR /home/soul
ENV RUST_LOG=info
EXPOSE 8080
# /data holds the user db, signing key, managed-roots list, scan state and the
# thumbnail cache; /music is where a library is mounted.
VOLUME ["/data", "/music"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD wget -q --spider http://127.0.0.1:8080/healthz || exit 1
# --config is global, so `docker run <image> admin user-list` still works: the
# subcommand (default "serve") replaces only the CMD.
ENTRYPOINT ["/usr/local/bin/soul-audio-server", "--config", "/etc/soul-audio-server/config.toml"]
CMD ["serve"]
