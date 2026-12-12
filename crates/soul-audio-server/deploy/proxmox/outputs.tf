output "ip_address" {
  description = "The VM's static IPv4."
  value       = var.vm_ip
}

output "vm_id" {
  description = "The Proxmox VM id."
  value       = proxmox_virtual_environment_vm.soul_audio_server.vm_id
}

output "url" {
  description = "Base URL to reach the server on the LAN."
  value       = "http://${var.vm_ip}:8080"
}
