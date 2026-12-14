# soul-audio-server Proxmox module

Provisions a Proxmox VM (via the `bpg/proxmox` provider) that runs
`ghcr.io/soulaudio/soul-audio-server` with Docker Compose and cloud-init. Data
and music live on an NFS export mounted at `/mnt/storage`: the `data/` subdir
persists `/data` (user db, signing key, scan state, thumbnail cache) and the
`music/` subdir is served at `/music` (read-only by default; set
`music_read_only = false` to allow admin-UI uploads, see [Uploads](#uploads)).

The container runs with `restart: always`, a `/healthz` healthcheck, and an
`autoheal` sidecar; a systemd unit waits for the NFS mount before starting
Compose, and the VM boots the server on power-on. See the full self-hosting
guide in `docs/SERVER.md`.

## Usage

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

The provider block (endpoint, API token) lives in the consuming root, not here.

## Inputs

| Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `proxmox_node` | yes | | Node to create the VM on. |
| `storage_name` | yes | | Datastore for the VM disk (e.g. `local-lvm`). |
| `image_file_id` | yes | | Ubuntu 24.04 cloud image file id on the node. |
| `vm_id` | yes | | VM id (convention: last octet of `vm_ip`). |
| `vm_ip` | yes | | Static IPv4, no mask. |
| `gateway` | yes | | Default gateway. |
| `ssh_public_key` | yes | | Key for the VM admin user. |
| `nfs_export` | yes | | NFS export mounted at `/mnt/storage`. |
| `music_read_only` | no | `true` | Mount music read-only (serve-only). Set `false` to allow admin-UI uploads (the NFS `music/` dir must then be writable by uid 10001). |
| `admin_password` | yes | | Bootstrap admin password (sensitive). |
| `admin_user` | no | `admin` | Bootstrap admin username. |
| `bridge` | no | `vmbr0` | Network bridge. |
| `dns_servers` | no | `8.8.8.8, 8.8.4.4` | DNS servers. |
| `cores` | no | `2` | vCPU cores. |
| `memory` | no | `1024` | RAM in MiB. |
| `disk_size` | no | `12` | Disk size in GiB. |
| `image_tag` | no | `latest` | Container image tag. |
| `public_url` | no | `""` | Public origin to advertise behind your own reverse proxy (ignored when `tls_domain` is set). |
| `metrics_token` | no | `""` | Enables the Prometheus `/metrics` endpoint when set. |
| `registry_auth` | no | `null` | `{host, user, token}` for a private image registry. |
| `tls_domain` | no | `""` | Serve HTTPS for this domain via a built-in Caddy + Bunny DNS-01 sidecar. |
| `bunny_api_key` | no | `""` | Bunny API key for the DNS-01 challenge (required with `tls_domain`). |
| `tls_email` | no | `""` | ACME contact email (optional). |

Outputs: `ip_address`, `vm_id`, `url`.

## TLS

By default the server listens on plain HTTP `:8080`, which is all the desktop
player needs for a LAN remote source.

Set `tls_domain` (plus `bunny_api_key`) to serve HTTPS under your own domain. A
Caddy sidecar, built with the `caddy-dns/bunny` plugin, obtains a real Let's
Encrypt certificate via a Bunny DNS-01 challenge (no inbound port), binds `:80`
(redirect) and `:443`, and reverse-proxies to the server; `public_url` is then
advertised as `https://<tls_domain>` automatically. Certificates persist on the
NFS export (`/mnt/storage/caddy`), so they survive VM rebuilds and avoid
re-issuance. Point a DNS A record for `tls_domain` at the VM's IP.

```hcl
  tls_domain    = "music.example.com"
  bunny_api_key = var.bunny_api_key
  tls_email     = "you@example.com"
```

For a different DNS provider or an existing reverse proxy, leave `tls_domain`
empty and front the plain `:8080` yourself (set `public_url`).

## Uploads

By default `music/` is mounted read-only, so the server is serve-only and the admin
UI's **Library → Upload** fails with a `500` (the write is rejected). Set
`music_read_only = false` to mount it read-write; the server (uid 10001 in the
container) can then store uploaded files under `/music`. The NFS export's `music/`
dir must be writable by that uid, so set the export's ownership/permissions (or its
`anonuid`/`all_squash` mapping) accordingly. See `docs/SERVER.md` "Uploads" for the
alternative of keeping an existing collection read-only and adding a separate
writable root.

## Validate a deploy

```sh
SOUL_ADMIN_PASSWORD=... ./scripts/validate.sh http://192.168.1.180:8080
```

Checks `/healthz`, waits for `/readyz`, logs in, confirms the library synced, and
streams a track over HTTP Range.
