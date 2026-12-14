variable "proxmox_node" {
  description = "Proxmox node name to create the VM on (e.g. pve)."
  type        = string
}

variable "storage_name" {
  description = "Proxmox datastore for the VM disk (e.g. local-lvm)."
  type        = string
}

variable "image_file_id" {
  description = "File id of the Ubuntu 24.04 cloud image already present on the node (e.g. local:iso/ubuntu-24.04-cloud.img, or a proxmox_virtual_environment_download_file id)."
  type        = string
}

variable "vm_id" {
  description = "Proxmox VM id. Convention: the last octet of vm_ip."
  type        = number
}

variable "vm_ip" {
  description = "Static IPv4 for the VM, without the mask (e.g. 192.168.1.180)."
  type        = string
}

variable "gateway" {
  description = "IPv4 default gateway (e.g. 192.168.1.1)."
  type        = string
}

variable "bridge" {
  description = "Proxmox network bridge."
  type        = string
  default     = "vmbr0"
}

variable "dns_servers" {
  description = "DNS servers for the VM."
  type        = list(string)
  default     = ["8.8.8.8", "8.8.4.4"]
}

variable "cores" {
  description = "vCPU cores."
  type        = number
  default     = 2
}

variable "memory" {
  description = "RAM in MiB."
  type        = number
  default     = 1024
}

variable "disk_size" {
  description = "VM disk size in GiB."
  type        = number
  default     = 12
}

variable "ssh_public_key" {
  description = "SSH public key authorized for the VM admin user."
  type        = string
}

variable "image_tag" {
  description = "soul-audio-server container image tag."
  type        = string
  default     = "latest"
}

variable "nfs_export" {
  description = "NFS export mounted at /mnt/storage in the VM; it gets data/ and music/ subdirs (e.g. 192.168.1.100:/mnt/storage/soul-server)."
  type        = string
}

variable "music_read_only" {
  description = "Mount the music library read-only (serve-only). Set false to let admins upload music through the web UI; the NFS music/ dir must then be writable by the container's service user (uid 10001). See docs/SERVER.md \"Uploads\"."
  type        = bool
  default     = true
}

variable "admin_user" {
  description = "Bootstrap admin username (seeded only while the user store is empty)."
  type        = string
  default     = "admin"
}

variable "admin_password" {
  description = "Bootstrap admin password (seeded only while the user store is empty)."
  type        = string
  sensitive   = true
}

variable "public_url" {
  description = "Public origin to advertise behind a reverse proxy, or empty for plain LAN HTTP."
  type        = string
  default     = ""
}

variable "metrics_token" {
  description = "Bearer token that enables the Prometheus /metrics endpoint; empty leaves it off."
  type        = string
  default     = ""
  sensitive   = true
}

variable "registry_auth" {
  description = "Optional {host, user, token} for a private image registry; leave null for the public GHCR image."
  type = object({
    host  = string
    user  = string
    token = string
  })
  default   = null
  sensitive = true
}

# --- Public TLS (optional) ---
# When tls_domain is set, a Caddy sidecar obtains a real Let's Encrypt cert for it
# via a Bunny DNS-01 challenge (no inbound port) and reverse-proxies to the server;
# public_url is then advertised as https://<tls_domain> automatically. Certs are
# persisted on the NFS export so they survive VM rebuilds and avoid re-issuance.
# Leave tls_domain empty for plain HTTP on :8080.

variable "tls_domain" {
  description = "Public domain to serve HTTPS for via the Caddy + Bunny DNS-01 sidecar (e.g. sas.soulaudio.co). Empty leaves the server on plain HTTP :8080."
  type        = string
  default     = ""
}

variable "bunny_api_key" {
  description = "Bunny API key for the DNS-01 challenge (the key that manages tls_domain's zone). Required when tls_domain is set."
  type        = string
  default     = ""
  sensitive   = true
}

variable "tls_email" {
  description = "ACME contact email for the certificate (optional; used for expiry notices)."
  type        = string
  default     = ""
}
