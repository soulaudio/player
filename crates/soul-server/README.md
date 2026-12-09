# soul-server

A self-hostable remote source server for [Soul Audio](https://github.com/soulaudio/soul-player-ng).
Point it at your music, and it serves that library (with HTTP Range streaming and
cover thumbnails) to Soul Audio desktop clients over an OAuth-authenticated API,
with a built-in web admin UI at `/admin` for managing users, library roots and
rescans, and for browsing the catalog.

It is a single static-ish binary with the admin UI embedded. Run it as a
container, from a release binary, or build it from source.

## Quick start (Docker)

```sh
docker run -d --name soul-server \
  -p 8080:8080 \
  -v soul-data:/data \
  -v /path/to/your/music:/music:ro \
  -e SOUL_ADMIN_USER=admin \
  -e SOUL_ADMIN_PASSWORD='change-me-now' \
  ghcr.io/soulaudio/soul-server:latest
```

Then open `http://localhost:8080/admin` and sign in with those credentials. The
server scans `/music` on start; add more roots or trigger a rescan from the UI.

Prefer Compose? A ready-to-edit `docker-compose.yml` sits next to this file:

```sh
docker compose up -d
```

### Image tags

- `ghcr.io/soulaudio/soul-server:latest` tracks the newest release.
- `ghcr.io/soulaudio/soul-server:X.Y.Z` pins an exact version.

Images are built for `linux/amd64` and `linux/arm64`.

## Configuration

The container reads `/etc/soul-server/config.toml`. The baked default listens on
`0.0.0.0:8080`, serves `/music`, and keeps state under `/data`. Override it by
mounting your own file over that path, or set these environment variables (handy
in Compose/Kubernetes without a custom config):

| Variable | Effect |
| --- | --- |
| `SOUL_ADMIN_USER`, `SOUL_ADMIN_PASSWORD` | On first start with an empty user database, seed one full admin from these. Ignored once any user exists, so rotate the password in the UI afterward. |
| `SOUL_PUBLIC_URL` | The public origin clients reach the server on, when a reverse proxy terminates TLS in front of it (e.g. `https://music.example.com`). Overrides `public_url` in the config. |
| `RUST_LOG` | Log filter, e.g. `RUST_LOG=soul_server=debug`. Defaults to `info`. Logs go to stdout (`docker logs`). |

The config file fields:

```toml
bind = "0.0.0.0:8080"          # address to listen on
roots = ["/music"]              # library directories to index (seed; see below)
db = "/data/users.json"         # user database; its directory also holds the
                                # signing key, managed-roots list, scan state and
                                # the thumbnail cache
# public_url = "https://music.example.com"   # see "Behind a reverse proxy"
# state_dir = "/data/state"                   # defaults to <db dir>/state
```

`roots` only seeds the library the first time. Once the server runs, the
managed-roots list is authoritative and lives in `/data/roots.json`; add or
remove roots from the admin UI (or the CLI below), not by editing `roots`.

## Volumes and persistence

Everything that must survive a restart lives under the `db` directory, so mount
one volume at `/data`:

- `users.json` (accounts), the EdDSA signing key, `roots.json` (managed roots),
- `state/` (durable per-root scan identity, so stream/playlist references stay
  stable across restarts, plus the thumbnail cache).

Mount your library at `/music` (read-only is fine unless you upload through the
UI). The container runs as a non-root user (uid 10001); for a bind mount, make
sure that uid can read your music (and write `/data`).

## Behind a reverse proxy

Terminate TLS at your proxy (Caddy, nginx, Traefik) and forward to the
container's `8080`. You must tell the server its public origin, or the OAuth
discovery document it hands clients will advertise its unreachable internal
address:

```sh
-e SOUL_PUBLIC_URL=https://music.example.com
```

Caddy example:

```
music.example.com {
    reverse_proxy localhost:8080
}
```

## Managing users from the CLI

User management is also available as a subcommand (the first user created is
always a full admin). The password is read from a hidden prompt or piped stdin,
never from the command line:

```sh
# Against a running container's data volume:
docker exec -it soul-server soul-server --config /etc/soul-server/config.toml \
  admin user-add alice --cap stream
# (prompts for a password)

docker exec soul-server soul-server --config /etc/soul-server/config.toml admin user-list
```

Capabilities: `stream`, `library:upload`, `library:manage`, `users:manage`, or
`*` for everything.

## Running the standalone binary

Release binaries for Linux (amd64, arm64) are attached to each
`soul-server-vX.Y.Z` release. Each archive contains the `soul-server` binary, a
`config.example.toml`, and this README.

```sh
tar xzf soul-server-X.Y.Z-linux-amd64.tar.gz
cd soul-server-X.Y.Z-linux-amd64
cp config.example.toml config.toml   # then edit bind / roots / db
./soul-server --config config.toml serve
```

### systemd

```ini
# /etc/systemd/system/soul-server.service
[Unit]
Description=Soul Audio remote source server
After=network-online.target
Wants=network-online.target

[Service]
User=soul
Group=soul
Environment=RUST_LOG=info
ExecStart=/usr/local/bin/soul-server --config /etc/soul-server/config.toml serve
Restart=on-failure
# Hardening (adjust ReadWritePaths to your db/state directory and roots):
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/soul-server

[Install]
WantedBy=multi-user.target
```

```sh
sudo useradd --system --home /var/lib/soul-server --create-home soul
sudo systemctl enable --now soul-server
```

## Building from source

Needs a stable Rust toolchain (the repo pins it via `rust-toolchain.toml`) and
Node 22 for the admin UI. From the repository root:

```sh
# 1. Build the admin UI so it gets embedded into the binary.
cd crates/soul-server/admin-ui && npm ci && npm run build && cd -
# 2. Build the server.
cargo build --release -p soul-server
# Binary at target/release/soul-server
```

Or build the container image (from the repository root):

```sh
docker build -f crates/soul-server/Dockerfile -t soul-server .
```

## License

Apache-2.0, (c) datadir s.r.o. See [LICENSE](../../LICENSE).
