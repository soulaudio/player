locals {
  hostname = "soul-audio-server"

  # With a TLS domain, the Caddy sidecar fronts HTTPS and the advertised origin is
  # https://<domain>; otherwise fall back to the explicit public_url (or empty for
  # plain LAN HTTP).
  tls_enabled    = var.tls_domain != ""
  public_url_eff = local.tls_enabled ? "https://${var.tls_domain}" : var.public_url

  # Read-only music is serve-only; drop the ":ro" suffix to let the admin UI upload
  # into the library (see docs/SERVER.md "Uploads").
  music_ro_suffix = var.music_read_only ? ":ro" : ""

  docker_compose = templatefile("${path.module}/templates/docker-compose.yml.tpl", {
    image_tag       = var.image_tag
    admin_user      = var.admin_user
    admin_password  = var.admin_password
    public_url      = local.public_url_eff
    metrics_token   = var.metrics_token
    tls_domain      = var.tls_domain
    bunny_api_key   = var.bunny_api_key
    music_ro_suffix = local.music_ro_suffix
  })
}

resource "proxmox_virtual_environment_file" "cloud_init" {
  content_type = "snippets"
  datastore_id = "local"
  node_name    = var.proxmox_node

  source_raw {
    file_name = "soul-audio-server-cloud-init.yml"
    data = templatefile("${path.module}/templates/cloud-init.yml.tpl", {
      hostname           = local.hostname
      ip_address         = var.vm_ip
      admin_ssh_user     = "soul"
      ssh_key            = var.ssh_public_key
      docker_compose_b64 = base64encode(local.docker_compose)
      nfs_export         = var.nfs_export
      registry_host      = var.registry_auth == null ? "" : var.registry_auth.host
      registry_user      = var.registry_auth == null ? "" : var.registry_auth.user
      registry_token     = var.registry_auth == null ? "" : var.registry_auth.token
      tls_domain         = var.tls_domain
      tls_email          = var.tls_email
    })
  }
}

resource "proxmox_virtual_environment_vm" "soul_audio_server" {
  name      = local.hostname
  node_name = var.proxmox_node
  vm_id     = var.vm_id
  on_boot   = true

  cpu {
    cores   = var.cores
    sockets = 1
    type    = "host"
  }

  memory {
    dedicated = var.memory
    floating  = var.memory
  }

  disk {
    datastore_id = var.storage_name
    file_id      = var.image_file_id
    interface    = "virtio0"
    iothread     = true
    discard      = "on"
    size         = var.disk_size
  }

  network_device {
    bridge = var.bridge
  }

  initialization {
    ip_config {
      ipv4 {
        address = "${var.vm_ip}/24"
        gateway = var.gateway
      }
    }
    user_data_file_id = proxmox_virtual_environment_file.cloud_init.id
    dns {
      servers = var.dns_servers
    }
  }

  agent {
    enabled = true
    timeout = "10m"
  }

  serial_device {}

  startup {
    order    = 20
    up_delay = 40
  }

  boot_order = ["virtio0"]

  lifecycle {
    ignore_changes = [initialization[0].user_data_file_id]
  }
}
