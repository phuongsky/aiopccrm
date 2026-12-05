# AI-OPC Zalo Bridge Sidecar

Standalone minimal sidecar service isolating `zca-js` (personal Zalo QR/cookie session bridge) from the Rust `opc-api` control plane (`HUONG_DAN_GO_BO_NODEJS_BACKEND.md` Step A4).

## Environment Variables

- `ZALO_BRIDGE_PORT` (default `8787`) — TCP port on `127.0.0.1`.
- `ZALO_BRIDGE_TOKEN` (optional) — Shared bearer secret verified via `Authorization: Bearer <token>` or `x-bridge-token`.
- Point `opc-api` at the bridge with `ZALO_SIDECAR_URL=http://127.0.0.1:8787`.

## Endpoints

- `GET /health` — Bridge health and whether `zca-js` is loaded.
- `GET /status` — Active session connectivity & authentication state.
- `GET /check-session` — Polls current Zalo session authentication status.
- `POST /manual-login` — Attaches or simulates an authenticated Zalo founder session.
- `POST /logout` — Clears the active Zalo session.
- `POST /webhook` — Receives inbound Zalo events into the poll buffer.
- `GET /messages` — Drains buffered inbound messages for `opc-core` polling.
- `POST /send` — Dispatches an outbound message via `zca-js` (or bridge simulation).

## Running

```bash
npm install
npm start
```
