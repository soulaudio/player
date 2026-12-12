# syntax=docker/dockerfile:1
#
# soul-audio-server container image. Build from the REPOSITORY ROOT so the Rust build
# can see the whole cargo workspace:
#
#   docker build -f crates/soul-audio-server/Dockerfile -t soul-audio-server .
#
# Stages: build the Vite admin UI; capture a cargo-chef recipe from the full
# workspace; cook dependencies into a layer keyed only on the manifests (so the
# server workflows' existing `cache-to: type=gha,mode=max` reuses it across
# source-only changes instead of recompiling every dependency on every build);
# compile the server with that UI embedded (rust-embed bakes
# crates/soul-audio-server/admin-ui/dist at compile time); then copy just the
# binary into a slim runtime.

# 1. Build the admin UI.
FROM node:22-slim AS ui
WORKDIR /ui
# Install deps against just the manifests first, so edits to app source don't
# bust the npm layer.
COPY crates/soul-audio-server/admin-ui/package.json crates/soul-audio-server/admin-ui/package-lock.json ./
RUN npm ci
COPY crates/soul-audio-server/admin-ui/ ./
RUN npm run build

# Shared chef base: the SAME Rust version in every chef-derived stage, which
# cargo-chef requires for the cooked-dependency layer to be reused.
FROM rust:1.93.1-slim-bookworm AS chef
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config git ca-certificates \
 && rm -rf /var/lib/apt/lists/*
# Pinned for the same reason as the release's cargo-packager: a tool that shapes
# the build should not change under us silently.
RUN cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /build

# 2. Capture the dependency recipe from the full workspace (manifests + lockfile).
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# 3. Cook dependencies (the cached layer), then build the server with the UI embedded.
FROM chef AS build
COPY --from=planner /build/recipe.json recipe.json
# `alloc-probe` is EXCLUDED from the root workspace and is its own `[workspace]`
# root, but soul-player-backend dev-depends on it by path, so cargo must RESOLVE
# its manifest when it computes the lockfile for the release build. It is a
# dev-dependency, so it is never compiled here, but cargo-chef's reconstructed
# skeleton omits an excluded, self-rooted path dep, which made an earlier `cook`
# fail reading crates/alloc-probe/Cargo.toml. Plant the manifest + a stub so
# resolution succeeds; the real `COPY . .` below replaces them.
COPY crates/alloc-probe/Cargo.toml crates/alloc-probe/Cargo.toml
RUN mkdir -p crates/alloc-probe/src && echo '// cargo-chef resolution stub' > crates/alloc-probe/src/lib.rs
# Depends only on recipe.json (the manifests), so the server workflows'
# `cache-to: type=gha,mode=max` caches + reuses this across source-only changes.
RUN cargo chef cook --release --recipe-path recipe.json -p soul-audio-server
COPY . .
COPY --from=ui /ui/dist crates/soul-audio-server/admin-ui/dist
# --locked: build exactly the committed Cargo.lock (fails if it is stale).
RUN cargo build --release --locked -p soul-audio-server

# 4. Runtime: just the binary, a default config, and a non-root user.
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
