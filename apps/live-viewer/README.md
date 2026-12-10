# LiveViewer Frontend

Viewer web app for LiveViewer, deployed as a static Vercel site.

Set this Vercel environment variable; `npm run build` writes it to `config.js`:

```sh
MARKET_DATA_BACKEND_URL=https://md-api.example.com
```

The viewer server (`crates/live_viewer`) should stay on Hetzner behind
Cloudflare Access/Tunnel and list the web app's origin (plus the backend's
public origin if the tunnel forwards its `Host` header instead of rewriting it
to `127.0.0.1:8787`) in `LIVE_VIEWER_ALLOWED_ORIGINS`.

Local static testing:

Run from `apps/live-viewer`:

```sh
npm test
npm run build
python3 -m http.server 8788
```
