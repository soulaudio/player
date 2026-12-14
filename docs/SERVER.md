# Soul Audio Server

`soul-audio-server` serves a music library to Soul Audio Player over the network. It indexes your
folders, hands the client the same `.soulidx` the desktop app builds locally, and streams
**the original file bytes**: no transcoding, no re-encoding, so a remote track is as
bit-perfect as a local one. The client decodes it with exactly the same pipeline.

It is a single binary plus one TOML file. It only reads your library to index and
serve it; the sole exception is the admin UI's **Upload** feature, which adds new
files to a writable root you opt into (see [Uploads](#uploads)).

## Run with Docker

The quickest path. The image bundles the admin UI and seeds its first admin from the
environment, so one command gives you a working server:

```sh
docker run -d --name soul-audio-server \
  -p 8080:8080 \
  -v soul-data:/data \
  -v /path/to/your/music:/music:ro \
  -e SOUL_ADMIN_USER=admin \
  -e SOUL_ADMIN_PASSWORD='change-me-now' \
  ghcr.io/soulaudio/soul-audio-server:latest
```

Open `http://localhost:8080/admin`, sign in, and change that password. A ready-to-edit
`docker-compose.yml` lives in `crates/soul-audio-server/`. Images are published for
`linux/amd64` and `linux/arm64`, tagged `:latest` and `:X.Y.Z`.

| Env var | Effect |
|---|---|
| `SOUL_ADMIN_USER`, `SOUL_ADMIN_PASSWORD` | Seed one full admin on first start with an empty database, then ignored (rotate the password in the UI). |
| `SOUL_PUBLIC_URL` | The public origin behind a reverse proxy (see [Behind a reverse proxy](#behind-a-reverse-proxy)); overrides `public_url`. |
| `RUST_LOG` | Log filter (default `info`); logs go to stdout, so `docker logs` shows them. |

The container reads `/etc/soul-audio-server/config.toml` (bind `0.0.0.0:8080`, roots `/music`,
db `/data/users.json`). Mount a volume at `/data` to persist users, the signing key, the
managed-roots list, scan state and the thumbnail cache; mount your library at `/music`.
Override any field by mounting your own file over that config path. The container runs as
a non-root user (uid 10001), so a bind-mounted `/data` must be writable by it. Mounting
`/music` read-only (`:ro`) keeps it serve-only; to let the admin UI upload music into it,
mount it read-write and make it writable by uid 10001 (see [Uploads](#uploads)).

## Build

The server is in the root workspace, on **stable** Rust, so no nightly is needed:

```sh
cargo build --release -p soul-audio-server
# → target/release/soul-audio-server
```

On Linux the build needs `pkg-config`, `libasound2-dev`, `libdbus-1-dev`, and
`libssl-dev` (see [DEVELOP.md](DEVELOP.md); the server itself doesn't open an audio
device, but it shares a workspace with crates that do).

## Configure

Copy [`soul-audio-server.example.toml`](../soul-audio-server.example.toml) and edit it:

```toml
bind = "127.0.0.1:8080"
roots = ["/srv/music"]
db = "/var/lib/soul-audio-server/users.json"
# public_url = "https://music.example.com"
```

| Key | Meaning |
|---|---|
| `bind` | Address to listen on. `127.0.0.1` is local-only, which is what you want when a reverse proxy sits in front. `0.0.0.0` accepts connections from the network. |
| `roots` | Library directories to index and serve. Read-only by default; a root must be on a writable mount (owned by the service user) to accept admin-UI **Uploads**. |
| `db` | Users, hashed credentials, and refresh tokens (a JSON file written atomically). The JWT signing key, `jwt_key.der`, is created next to it. |
| `public_url` | The base URL clients reach the server on, when that differs from `bind`. See [Behind a reverse proxy](#behind-a-reverse-proxy). |
| `state_dir` | Where the server keeps durable scan state (library identity + metadata) and the thumbnail cache. Defaults to `<db parent>/state`. Persisting the identity here keeps each library's `source_uid` stable across restarts, so clients' remote references stay valid. |

## Uploads

The admin UI can add music to the server: **Library → Upload** takes dropped files
or a whole folder, stores them under a managed root (preserving the folder layout),
and rescans so they appear in the library. This is the **only** operation that writes
into a library root, so it needs a root the service user (uid `10001` in the container)
can write to.

By default `/music` is mounted read-only (`:ro`), which makes the server serve-only:
existing files play, but every upload fails with `500 {"error": "server error"}` (the
write is rejected; the underlying `Read-only file system` error is in the server log,
`docker logs`). The client deliberately sees only the generic message. To enable
uploads, give the server a writable root one of two ways:

- **Write into your library.** Mount your music read-write, i.e. drop the `:ro`
  (`-v /path/to/your/music:/music`), and make that directory writable by uid `10001`.
  The hardened compose (`read_only: true`) still allows this: only the container's own
  root filesystem is read-only, not the `/data` volume or your `/music` bind mount.
- **Keep an existing collection untouched.** Leave `/music:ro` and mount a second,
  writable directory as another root, then add it from **Library → Roots**. Uploads
  land there (chosen per upload in the UI) and your original collection is never
  written to.

With the Proxmox module, set `music_read_only = false` (see its README). Uploaded files
are indexed by the single rescan the UI issues once a batch finishes, then served like
any other track.

## Add a user

There is no self-registration and no default account: an empty `db` means nobody can log
in. Create accounts from the CLI (the first user created is always a full admin):

```sh
soul-audio-server --config soul-audio-server.toml admin user-add alice --cap stream
# Password for alice: ‹prompted, not echoed›
```

The password is read from a hidden prompt, or from piped stdin for scripting
(`... admin user-add alice < pwfile`); it is never a command-line argument, so it stays
out of your shell history and the process table. Capabilities are granted with `--cap`
(repeatable): `stream`, `library:upload`, `library:manage`, `users:manage`, or `*`.
Passwords are stored as Argon2id hashes; refresh tokens are stored only as SHA-256
digests, so the `db` file cannot be replayed as a credential if it leaks. It is still the
server's identity, so keep it readable only by the service user.

For an unattended container, seed the first admin from the environment instead (see
[Run with Docker](#run-with-docker)).

## Run

```sh
soul-audio-server --config soul-audio-server.toml serve
```

The server binds and answers immediately; the library is scanned in the background and
swapped in when it finishes. On a cold first run over a large collection the admin UI is
reachable right away but shows an empty library until the scan completes (`/readyz` returns
`503` with `status: "scanning"` until then, `200` after). A warm restart reuses the
persisted scan state, so the full library is back within seconds.

### As a systemd service

```ini
# /etc/systemd/system/soul-audio-server.service
[Unit]
Description=Soul Audio Server
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/soul-audio-server --config /etc/soul-audio-server.toml serve
DynamicUser=yes
StateDirectory=soul-audio-server
# Needs read access to your library; everything else stays locked down.
ReadOnlyPaths=/srv/music
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

With `DynamicUser=yes` and `StateDirectory=soul-audio-server`, point `db` at
`/var/lib/soul-audio-server/users.json`, which systemd creates and owns for you.

```sh
sudo systemctl enable --now soul-audio-server
```

Run `admin user-add` as the same user that owns the state directory, or the server won't
be able to read what you wrote.

## Observability

### Health checks

Two unauthenticated endpoints for orchestrators and uptime monitors:

| Endpoint | Meaning |
|---|---|
| `GET /healthz` | Liveness: `200` whenever the process is up and serving. |
| `GET /readyz` | Readiness: `200` once the initial library scan has finished, `503` (`status: "scanning"`) while it is still running in the background. |

`/v0/ping` also exists and additionally reports the server and index version, but it is part of the client API; use `/healthz` for probes. The container's `HEALTHCHECK` uses `/healthz`. A Kubernetes example:

```yaml
livenessProbe:
  httpGet: { path: /healthz, port: 8080 }
readinessProbe:
  httpGet: { path: /readyz, port: 8080 }
```

### Metrics (Prometheus)

`GET /metrics` serves Prometheus text, but **only when you set a token**, so metrics are never exposed to the open internet unasked. Set `metrics_token` in the config (or `SOUL_METRICS_TOKEN` in the environment), then scrape with that bearer token:

```yaml
# prometheus.yml
scrape_configs:
  - job_name: soul-audio-server
    authorization:
      type: Bearer
      credentials: your-metrics-token
    static_configs:
      - targets: ["soul-audio-server:8080"]
```

Series (prefix `soul_audio_server_`): `build_info{version}`, `uptime_seconds`, `index_version`, `v0_requests_total`, `bytes_served_total`, `http_responses_total{status}` (bucketed `2xx`/`3xx`/`4xx`/`5xx`), and `http_requests_in_flight`. The token guards the endpoint, but keep it on your private network or behind the proxy regardless.

### Logs

Logs go to stdout (so `docker logs` and journald capture them), filtered by `RUST_LOG` (default `info`). Per-request access logs come from the HTTP trace layer: `RUST_LOG=tower_http=debug,soul_audio_server=info` turns them on, and server-error (`5xx`) responses are logged regardless.

### Shutdown

The server drains in-flight requests on `SIGTERM` (how `docker stop`, systemd and Kubernetes ask it to stop) and `Ctrl-C`, so streams and writes finish instead of being cut off.

## Backups

Back up the `db` directory (`/data` in the container). It holds the user database, the EdDSA signing key (`jwt_key.der`), the managed-roots list and the durable scan identity. Losing the signing key invalidates every issued token (all clients must log in again); losing the database loses accounts. The server only reads your music folders (admin [Uploads](#uploads) are the one exception), so aside from files you upload they are not part of the server's state; cover uploaded music with your normal file backups.

## Putting it on the network

**`soul-audio-server` speaks plain HTTP and does not terminate TLS.** Exposing it directly to
the internet would put passwords and media in the clear. Three sane deployments:

- **LAN only.** `bind = "0.0.0.0:8080"`, no proxy. Fine inside a trusted network.
- **Over a VPN** (WireGuard, Tailscale). Bind to the VPN interface. No proxy needed,
  nothing exposed.
- **Public, behind a TLS reverse proxy.** The setup below.

### Behind a reverse proxy

The client discovers the login endpoints from
`GET /.well-known/openid-configuration`, and the server builds every URL in that
document from its issuer. Unset, the issuer is `http://{bind}`, your *internal* address,
which the client's browser cannot reach. So behind a proxy, `public_url` is **required**:

```toml
bind = "127.0.0.1:8080"
public_url = "https://music.example.com"
```

Then proxy the whole origin, not a subpath. `/.well-known/`, `/authorize`, `/token`,
`/revoke`, `/jwks`, and `/v0/` all have to land on the server at the same paths:

```nginx
server {
    listen 443 ssl;
    server_name music.example.com;
    # ssl_certificate … (certbot, or whatever issues your cert)

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        # Streaming: don't buffer whole tracks, and let long reads finish.
        proxy_buffering off;
        proxy_read_timeout 300s;
    }
}
```

Caddy needs no more than `music.example.com { reverse_proxy 127.0.0.1:8080 }`.

Changing `public_url` later invalidates tokens already issued (the issuer is stamped
into each one and checked on every request), so every client logs in again. Pick the
hostname before you hand the server to anyone.

## Proxmox

Proxmox runs the server exactly like any Linux host: either a VM (recommended,
and what the Terraform module below automates) or an LXC container.

### VM with Docker Compose (recommended)

Create an Ubuntu 24.04 VM, install Docker, then drop in the compose file from
"Run with Docker" above. Mount your music (read-only by default; drop `:ro` to
allow admin-UI [Uploads](#uploads)) and keep `/data` on a persistent volume. This
is the exact shape the Terraform module provisions.

### LXC container

A lightweight alternative. Two ways to run inside the LXC:

- **Docker inside the LXC**: run the compose file as above. Unprivileged LXCs
  have keyctl/overlayfs quirks with Docker; use a privileged LXC or a small
  Docker VM if you hit them.
- **Native binary + systemd**: install the `soul-audio-server` binary and use the
  systemd unit from "As a systemd service" above, no Docker.

Mount your library read-only into the container:

```sh
# On the Proxmox host, for container <id>:
pct set <id> -mp0 /pool/music,mp=/music,ro=1
```

In an **unprivileged** LXC the service user (uid `10001`) is remapped to host uid
`110001`, which must be able to read the mounted library. Either run a privileged
LXC, or grant the mapped uid read access to the music tree.

### Deploy with Terraform

A reusable Terraform module provisions the VM path on any Proxmox host that uses
the `bpg/proxmox` provider. See `crates/soul-audio-server/deploy/proxmox/` for the
module and its README. Minimal usage:

```hcl
module "soul_audio_server" {
  source         = "git::https://github.com/soulaudio/player.git//crates/soul-audio-server/deploy/proxmox?ref=soul-audio-server-v0.1.0"
  proxmox_node   = "pve"
  storage_name   = "local-lvm"
  image_file_id  = "local:iso/ubuntu-24.04-cloud.img"
  vm_id          = 180
  vm_ip          = "192.168.1.180"
  gateway        = "192.168.1.1"
  ssh_public_key = file("~/.ssh/id_ed25519.pub")
  nfs_export     = "192.168.1.100:/mnt/storage/soul-audio-server"
  admin_user     = "admin"
  admin_password = var.soul_admin_password
}
```

To serve HTTPS under your own domain, add `tls_domain` (plus `bunny_api_key`):
the module runs a Caddy + Bunny DNS-01 sidecar that gets a real Let's Encrypt
certificate (no inbound port) and advertises `public_url` as `https://<domain>`.
See the module README for details.

To let admins add music through the web UI, set `music_read_only = false`; the
NFS `music/` dir is then mounted read-write and must be writable by the container's
service user (uid 10001). It defaults to `true` (serve-only). See [Uploads](#uploads).

## Connect from the player

In Soul Audio Player: **Settings → Sources → Add → Remote**, enter the server URL
(`https://music.example.com`), and log in. The login opens your **system browser**:
the app never sees your password. The refresh token is kept in the OS keychain.

The remote library then merges into the normal Albums / Artists / Tracks views alongside
your local folders.

## The wire protocol

Useful if you want to write another client. `/v0/*` requires
`Authorization: Bearer <access token>`; the auth endpoints are unauthenticated.

| Method & path | What it does |
|---|---|
| `GET /v0/ping` | Health, server version, library version/etag. Unauthenticated. |
| `GET /v0/index` | The library `.soulidx`. Sends `ETag`; honours `If-None-Match` with `304`. |
| `GET /v0/track/{id}` | The original file bytes. Supports `Range` (`206`), `Content-Type` from the codec, no transcode. |
| `GET /v0/side/{source_uid}/{album_uid}/{n}` | Side-file bytes (booklet/cover/log/lyrics…): side file `n` of the album, `Content-Type` from the file kind, `ETag` + `If-None-Match` (`304`), `Range` (`206`/`416`). Carries `X-Soul-Index-Version`. |
| `GET /v0/thumb/{source_uid}/{album_uid}/{n\|cover}?size=S` | A JPEG thumbnail of side-file image `n`, or the album's chosen `cover`. `size` snaps to `{128,256,512,1024}` (default 256). JXL/AVIF/HEIC → `415`. Carries `X-Soul-Index-Version`. |
| `GET /v0/art/{album_id}` | **Retired** → `410 Gone` (superseded by `/v0/thumb`). |
| `GET /.well-known/openid-configuration` | OIDC discovery: where the endpoints below live. |
| `GET /jwks` | The JSON Web Key Set for verifying access tokens. |
| `GET`/`POST /authorize` | Authorization Code + PKCE login (RFC 8252 loopback redirect). |
| `POST /token` | Code → tokens, and refresh-token rotation. |
| `POST /revoke` | Revoke a refresh token. |

The index is the same `.soulidx` the desktop bakes, so a server and its clients must run the
same index format version. The format is **v9** (per-source identity + side files); a client on a
different format version reading this server (or the reverse) sees an empty remote library until
both are updated.

### Addressing side files and thumbnails (`X-Soul-Index-Version`, `409`)

`/v0/side` and `/v0/thumb` address a file by `source_uid` + `album_uid` (both stable across rebakes)
plus the side-file **index `n`** within that album. The `n → file` mapping is read from the
`.soulidx` the client already fetched, and it can shift when the server rebakes its library (a new
side file inserted ahead of `n`). Every side/thumb response therefore carries
`X-Soul-Index-Version: <v>`, the index version it was resolved against. A client that baked its
catalog at version `v` may echo `X-Soul-Index-Version: <v>` on the request; if it no longer matches
the server's current version the server replies `409 Conflict` (with the current version header)
rather than risk serving the wrong image. On a `409` the client refetches `/v0/index` and retries
with the fresh `n`. A client that sends no version header is always served against the current index.

Both endpoints support HTTP `Range` (including the suffix form `bytes=-N` for the last `N` bytes):
a satisfiable range returns `206 Partial Content` with `Content-Range`, an unsatisfiable one
`416 Range Not Satisfiable` with `Content-Range: bytes */<len>`. `ETag`/`If-None-Match` yields `304`
for an unchanged side file. The `source_uid` is written as 16 lowercase hex digits.

`/v0/thumb` decodes under tight limits (≤ 64 MB input, ≤ 100 Mpx) on a bounded pool (at most two
concurrent decodes) and disk-caches the JPEG under the server's `state_dir`. The server's library
identity (and so each `source_uid`) is itself persisted durably under `state_dir`, so it is stable
across restarts and a client's remote references keep resolving.

Access tokens are EdDSA (Ed25519) JWTs, audience `soul-audio-player`, scope `library`, valid
one hour. Refresh tokens rotate on every use: redeeming one invalidates it, so a leaked
token is good for at most a single use before the legitimate client's next refresh kills
it.

The server is hexagonal: the domain speaks only its own types, and the HTTP protocol is
one adapter in `crates/soul-audio-server/src/proto/`. A second protocol (OpenSubsonic, say)
would slot in beside it without touching the domain.
