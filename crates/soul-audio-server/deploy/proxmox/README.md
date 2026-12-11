# soul-audio-server Proxmox module

Provisions a Proxmox VM (via the `bpg/proxmox` provider) that runs
`ghcr.io/soulaudio/soul-audio-server` with Docker Compose and cloud-init. Data
and music live on an NFS export mounted at `/mnt/storage`: the `data/` subdir
persists `/data` (user db, signing key, scan state, thumbnail cache) and the
`music/` subdir is served read-only at `/music`.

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
| `admin_password` | yes | | Bootstrap admin password (sensitive). |
| `admin_user` | no | `admin` | Bootstrap admin username. |
| `bridge` | no | `vmbr0` | Network bridge. |
| `dns_servers` | no | `8.8.8.8, 8.8.4.4` | DNS servers. |
| `cores` | no | `2` | vCPU cores. |
| `memory` | no | `1024` | RAM in MiB. |
| `disk_size` | no | `12` | Disk size in GiB. |
| `image_tag` | no | `latest` | Container image tag. |
| `public_url` | no | `""` | Public origin to advertise behind a reverse proxy. |
| `metrics_token` | no | `""` | Enables the Prometheus `/metrics` endpoint when set. |
| `registry_auth` | no | `null` | `{host, user, token}` for a private image registry. |

Outputs: `ip_address`, `vm_id`, `url`.

## TLS

The server listens on plain HTTP `:8080`, which is all the desktop player needs
for a LAN remote source. For a public origin, terminate TLS at a reverse proxy
and set `public_url` to the public URL.

## Validate a deploy

```sh
SOUL_ADMIN_PASSWORD=... ./scripts/validate.sh http://192.168.1.180:8080
```

Checks `/healthz`, waits for `/readyz`, logs in, confirms the library synced, and
streams a track over HTTP Range.
