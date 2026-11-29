# rdp-gateway

Browser access to a KDE Plasma desktop over [KRDP](https://invent.kde.org/plasma/krdp), with no
client install. The gateway is the RDP client (IronRDP): it forwards KRDP's H.264 stream untouched
over a WebSocket, and the page decodes it with WebCodecs and draws each frame straight onto a canvas.

```
Browser ──https/wss──► Cloudflare Access + Tunnel ──► rdp-gateway ──TLS (pinned)──► KRDP :3389
```

## Features

- H.264 (AVC420) video from KRDP's graphics pipeline, decoded in the browser; no server-side
  transcoding. Frame acknowledgements are held until the browser has decoded a frame, so KRDP slows
  down instead of the page dropping frames.
- Remote mouse cursor, mouse and keyboard input (modifiers are re-synced after Alt+Tab).
- The desktop scales to the browser window; optional fullscreen.
- Access control: every `/ws` connection needs a valid Cloudflare Access JWT and a same-origin
  request. An optional email allow-list and a session limit apply on top.
- KRDP's certificate is pinned by SHA-256 fingerprint; a mismatch aborts the connection.
- The Linux password goes to KRDP (PAM) and is never logged or stored.

Not supported: audio (KRDP 6.8 has no audio channel), clipboard, multiple monitors, file transfer.

## Requirements

- KRDP 6.8+ on the target machine, with H.264 enabled.
- A browser with WebCodecs H.264 decoding (current Firefox or Chromium).
- Cloudflare Access in front of the gateway (or `AUTH_MODE=none` on loopback for local testing).

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `RDP_TARGET` | required | KRDP address, e.g. `host.docker.internal:3389`. Fixed: clients cannot choose a target. |
| `RDP_CERT_PATH` / `RDP_CERT_FINGERPRINT` | one required | KRDP certificate (PEM) to pin, or its SHA-256 DER fingerprint in hex. |
| `AUTH_MODE` | `cloudflare` | `cloudflare`, or `none` (only allowed on a loopback `LISTEN_ADDR`). |
| `CF_ACCESS_TEAM_DOMAIN` | required for `cloudflare` | e.g. `yourteam.cloudflareaccess.com`. |
| `CF_ACCESS_AUD` | required for `cloudflare` | Application audience (AUD) tag. |
| `ALLOWED_EMAILS` | empty (any Access user) | Comma-separated allow-list. |
| `MAX_SESSIONS` | `2` | Concurrent RDP sessions. |
| `LISTEN_ADDR` | `0.0.0.0:8080` | |
| `SELFTEST_ONLY` | `false` | Serve only the browser self-test page (`/selftest.html`). |
| `RUST_LOG` | | e.g. `info,ironrdp_egfx::client=error`. |

## Run

```sh
docker build -t rdp-gateway .
docker run --rm -p 127.0.0.1:8080:8080 \
  --add-host host.docker.internal:host-gateway \
  -v ~/.local/share/krdpserver/krdp.crt:/krdp/krdp.crt:ro \
  -e RDP_TARGET=host.docker.internal:3389 -e RDP_CERT_PATH=/krdp/krdp.crt \
  -e CF_ACCESS_TEAM_DOMAIN=yourteam.cloudflareaccess.com -e CF_ACCESS_AUD=... \
  rdp-gateway
```

Put a Cloudflare Access application on the hostname before routing the tunnel to the gateway.
Open the page with `?debug` to see fps, bitrate and decoder queue depth.

## Performance

The frame rate is bound by KRDP's capture and encode, not by the gateway. On an i5-8250U with
UHD 620 (VAAPI), expect about 40 fps at 1080p. KRDP can be forced to encode on the CPU with
`KPIPEWIRE_FORCE_ENCODER=libx264` in its service environment.

## Development

```sh
cargo test
node --test tests/js
```
