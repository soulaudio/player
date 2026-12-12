#cloud-config
hostname: ${hostname}
manage_etc_hosts: true
fqdn: ${hostname}.local

users:
  - name: ${admin_ssh_user}
    groups: [sudo, docker]
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    ssh_authorized_keys:
      - ${ssh_key}

package_update: true
package_upgrade: true
packages:
  - ca-certificates
  - curl
  - jq
  - nfs-common
  - qemu-guest-agent

write_files:
  - path: /opt/soul-audio-server/docker-compose.yml
    encoding: b64
    content: ${docker_compose_b64}
    permissions: "0644"
  - path: /etc/systemd/system/soul-audio-server.service
    permissions: "0644"
    content: |
      [Unit]
      Description=soul-audio-server (Docker Compose)
      Requires=docker.service remote-fs.target
      After=docker.service network-online.target remote-fs.target
      Wants=network-online.target
      [Service]
      Type=oneshot
      RemainAfterExit=yes
      WorkingDirectory=/opt/soul-audio-server
      ExecStartPre=/bin/bash -c 'until mountpoint -q /mnt/storage; do sleep 2; done'
      ExecStart=/usr/bin/docker compose up -d
      ExecStop=/usr/bin/docker compose down
      TimeoutStartSec=300
      [Install]
      WantedBy=multi-user.target
%{ if tls_domain != "" ~}
  - path: /opt/soul-audio-server/caddy/Dockerfile
    permissions: "0644"
    content: |
      FROM caddy:2-builder AS builder
      RUN xcaddy build --with github.com/caddy-dns/bunny
      FROM caddy:2
      COPY --from=builder /usr/bin/caddy /usr/bin/caddy
  - path: /opt/soul-audio-server/caddy/Caddyfile
    permissions: "0644"
    content: |
%{ if tls_email != "" ~}
      {
        email ${tls_email}
      }
%{ endif ~}
      ${tls_domain} {
        reverse_proxy soul-audio-server:8080
        tls {
          dns bunny {env.BUNNY_API_KEY}
        }
      }
%{ endif ~}

runcmd:
  - systemctl enable --now qemu-guest-agent
  - mkdir -p /mnt/storage
  - mount -t nfs4 -o rw,relatime,vers=4.2,hard,proto=tcp,timeo=600,retrans=2,sec=sys,_netdev ${nfs_export} /mnt/storage
  - echo "${nfs_export} /mnt/storage nfs4 rw,relatime,vers=4.2,hard,proto=tcp,timeo=600,retrans=2,sec=sys,_netdev,nofail 0 0" >> /etc/fstab
  - 'mountpoint -q /mnt/storage || (echo "ERROR: NFS not mounted" && exit 1)'
  - mkdir -p /mnt/storage/data /mnt/storage/music
%{ if tls_domain != "" ~}
  - mkdir -p /mnt/storage/caddy
%{ endif ~}
  - curl -fsSL https://get.docker.com | sh
  - systemctl enable --now docker
  - usermod -aG docker ${admin_ssh_user}
  - '[ -n "${registry_host}" ] && (echo "${registry_token}" | docker login ${registry_host} -u "${registry_user}" --password-stdin) || echo "public image, no registry login"'
  - systemctl daemon-reload
  - systemctl enable soul-audio-server.service
  - cd /opt/soul-audio-server && docker compose up -d

%{ if tls_domain != "" ~}
final_message: "soul-audio-server ready at https://${tls_domain} (LAN IP ${ip_address})"
%{ else ~}
final_message: "soul-audio-server ready at http://${ip_address}:8080"
%{ endif ~}
