# Soul Audio Server

A self-hostable remote source server for
[Soul Audio](https://github.com/soulaudio/player): point it at your music and it
serves that library (bit-perfect HTTP Range streaming plus cover thumbnails) to Soul Audio
clients over an OAuth-authenticated API, with a built-in web admin UI at `/admin`. One
binary with the UI embedded.

## Run it

Container (the image seeds its first admin from the environment, so this is all it takes):

```sh
docker run -d --name soul-audio-server -p 8080:8080 \
  -v soul-data:/data -v /path/to/your/music:/music:ro \
  -e SOUL_ADMIN_USER=admin -e SOUL_ADMIN_PASSWORD='change-me-now' \
  ghcr.io/soulaudio/soul-audio-server:latest
```

A ready-to-edit `docker-compose.yml` sits next to this file.

Standalone binary (release archives attach the binary, a `config.example.toml`, and the
full guide):

```sh
cp config.example.toml config.toml   # then edit bind / roots / db
./soul-audio-server --config config.toml serve
```

Then open `http://localhost:8080/admin`.

## Full guide

[docs/SERVER.md](https://github.com/soulaudio/player/blob/main/docs/SERVER.md) is
the complete, drift-checked reference: configuration, user management, Docker, systemd,
running behind a TLS reverse proxy, and the `/v0` wire protocol.

## License

Apache-2.0, (c) datadir s.r.o. See [LICENSE](../../LICENSE).
