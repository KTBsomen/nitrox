# WebSocket & Real-Time Rooms Guide

Nitrox provides **native, production-ready WebSocket support (`ws://` and `wss://`) directly on the same HTTP port**, powered by Hyper connection upgrades (`with_upgrades()`) and `tokio-tungstenite`.

There is **zero handshake or socket-splitting boilerplate**: register routes with `app.ws(...)`, `app.ws_with(...)`, `router.ws(...)`, or `router.ws_with(...)`, and Nitrox handles RFC 6455 upgrades, framing, bounded queues, and automatic room cleanup on disconnect.

Run the live multi-scenario example (includes an interactive browser client):
```bash
cargo run --example websocket_demo
```

---

## Table of Contents

1. [How Browser `ws://` and `wss://` Work With Nitrox](#how-browser-ws-and-wss-work-with-nitrox)
2. [Scenario 1: Minimal Echo & JSON WebSocket (`app.ws`)](#scenario-1-minimal-echo--json-websocket-appws)
3. [Scenario 2: Multi-Room Chat & Broadcasts (`WsServer` + `WsRoom`)](#scenario-2-multi-room-chat--broadcasts-wsserver--wsroom)
4. [Scenario 3: Authenticated WebSockets (`app.ws_with` Middleware)](#scenario-3-authenticated-websockets-appws_with-middleware)
5. [Scenario 4: HTTP Endpoints Pushing Events to WebSockets (`send_to` & `broadcast`)](#scenario-4-http-endpoints-pushing-events-to-websockets-send_to--broadcast)
6. [Scenario 5: Modular WebSocket Sub-Routers (`Router::with_state`)](#scenario-5-modular-websocket-sub-routers-routerwith_state)
7. [Scenario 6: Binary Frames, Heartbeats & Graceful Close](#scenario-6-binary-frames-heartbeats--graceful-close)
8. [Deploying `wss://` Behind Nginx / Caddy / Reverse Proxies](#deploying-wss-behind-nginx--caddy--reverse-proxies)
9. [Production & Concurrency Best Practices](#production--concurrency-best-practices)

---

## How Browser `ws://` and `wss://` Work With Nitrox

1. A browser connects to `new WebSocket("ws://localhost:3000/ws/chat/lobby")` (or `wss://api.example.com/ws/chat/lobby` behind TLS).
2. The upgrade request passes through Nitrox's **router** and **middlewares** (CORS, rate limiting, JWT auth) *before* upgrading.
3. If middlewares allow the request, Nitrox automatically validates `Sec-WebSocket-Key`, responds with `101 Switching Protocols`, wraps the upgraded Hyper socket in `tokio_tungstenite::WebSocketStream`, and hands you a clean [`WebSocket<S>`](../src/websocket.rs) session.
4. When your handler exits or the client drops the connection, `WebSocket<S>`'s `Drop` guard **automatically** stops any background writer task and removes the connection from `WsServer` and all `WsRoom`s.

---

## Scenario 1: Minimal Echo & JSON WebSocket (`app.ws`)

No `tokio-tungstenite` imports or manual `accept_async` needed:

```rust
use nitrox::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let app = Nitrox::new();

    app.ws("/ws/echo", |mut socket| async move {
        // Send JSON greeting immediately after handshake
        let _ = socket
            .send_json(&json!({ "connected": true, "id": socket.id() }))
            .await;

        while let Some(msg) = socket.recv().await {
            match msg {
                WsMessage::Text(text) => {
                    let _ = socket.send_text(format!("Echo: {}", text)).await;
                }
                WsMessage::Binary(bytes) => {
                    let _ = socket.send_binary(bytes).await;
                }
                WsMessage::Close => break,
                _ => {}
            }
        }
    });

    app.listen(3000).await
}
```

### Browser Client
```javascript
const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
const ws = new WebSocket(`${proto}${location.host}/ws/echo`);
ws.onmessage = (event) => console.log('Server:', event.data);
ws.onopen = () => ws.send('Hello Nitrox!');
```

---

## Scenario 2: Multi-Room Chat & Broadcasts (`WsServer` + `WsRoom`)

Put `WsServer` directly in your `AppState` (it is already `Clone + Send + Sync`—no outer `Mutex`!). Call `socket.attach(&socket.state.ws)` once at the top of your `app.ws` handler to connect that socket to `WsServer` broadcasts and rooms:

```rust
use nitrox::prelude::*;

struct AppState {
    ws: WsServer,
}

#[tokio::main]
async fn main() -> Result<()> {
    let app = Nitrox::with_state(AppState {
        ws: WsServer::new(),
    });

    app.ws("/ws/chat/:room", |mut socket| async move {
        let room = socket.param("room").cloned().unwrap_or_else(|| "lobby".into());

        // 1. Register bounded outbound queue (capacity 64) in WsServer
        socket.attach(&socket.state.ws);

        // 2. Join room (auto-created if new)
        socket.state.ws.join_room(&room, socket.id().to_string());

        while let Some(msg) = socket.recv().await {
            if let WsMessage::Text(text) = msg {
                socket
                    .state
                    .ws
                    .broadcast_to_room(&room, WsMessage::Text(text))
                    .await;
            }
        }
        // When the loop ends or client closes the tab, `socket` drops and
        // automatically unregisters from `WsServer` and leaves every room!
    });

    app.listen(3000).await
}
```

---

## Scenario 3: Authenticated WebSockets (`app.ws_with` Middleware)

Because WebSocket upgrades start as HTTP `GET` requests, you can attach normal Nitrox middlewares using `app.ws_with` or `router.ws_with`. If authentication fails, return `401 Unauthorized`—the socket is rejected **before** the `101` upgrade happens!

Use `req.set(user)` in the middleware and `socket.must_get::<AuthUser>()` inside the WebSocket handler:

```rust
#[derive(Clone)]
struct AuthUser {
    id: String,
}

async fn require_ws_auth(
    mut req: Request<AppState>,
    res: Response,
    next: Next<AppState>,
) -> Response {
    // Browsers commonly send tokens via query `?token=...` or cookies during WS handshakes
    let token = req.bearer_token().or_else(|| req.query_param("token"));

    if token != Some("valid-secret") {
        return res.status(401).json(json!({ "error": "Unauthorized" }));
    }

    req.set(AuthUser { id: "user_42".into() });
    next(req, res).await
}

// Register with middleware:
app.ws_with("/ws/private", require_ws_auth, |mut socket| async move {
    let user = socket.must_get::<AuthUser>().clone();
    let _ = socket.send_text(format!("Authenticated as {}", user.id)).await;

    while let Some(msg) = socket.recv().await {
        if let WsMessage::Text(text) = msg {
            let _ = socket.send_text(format!("{}: {}", user.id, text)).await;
        }
    }
});
```

---

## Scenario 4: HTTP Endpoints Pushing Events to WebSockets (`send_to` & `broadcast`)

HTTP routes and WebSocket routes share the exact same `AppState` (`req.state.ws` and `socket.state.ws`), making webhook-to-client real-time pushes trivial:

```rust
// Global announcement to every active socket
app.post("/api/announce", |req, res| async move {
    let msg: String = req.json()?;
    req.state.ws.broadcast(WsMessage::Text(msg)).await;
    Ok(res.json(json!({ "active": req.state.ws.connection_count() })))
});

// Direct 1-to-1 notification using ConnectionId
app.post("/api/dm/:conn_id", |req, res| async move {
    let conn_id = req.param("conn_id").or_nitrox_error(400)?.clone();
    let delivered = req
        .state
        .ws
        .send_to(&conn_id, WsMessage::Text("Your payout succeeded".into()))
        .await;

    Ok(res.json(json!({ "delivered": delivered })))
});
```

---

## Scenario 5: Modular WebSocket Sub-Routers (`Router::with_state`)

Group WebSocket routes in feature modules and mount them with `app.mount(...)`:

```rust
pub fn realtime_router() -> Router<AppState> {
    let mut router = Router::with_state();

    router.ws("/feed", |mut socket| async move {
        socket.attach(&socket.state.ws);
        while let Some(_) = socket.recv().await {}
    });

    router.ws_with("/admin", require_ws_auth, |mut socket| async move {
        let _ = socket.send_text("Admin telemetry connected").await;
        while let Some(_) = socket.recv().await {}
    });

    router
}

// In main.rs:
app.mount("/ws", realtime_router()); // Exposes /ws/feed and /ws/admin
```

---

## Scenario 6: Binary Frames, Heartbeats & Graceful Close

- **Binary payloads:** `socket.send_binary(vec![1, 2, 3]).await` or `ws.send_to(&id, WsMessage::Binary(bytes)).await`.
- **Keepalive Pings:** `tokio-tungstenite` automatically replies with `Pong` to inbound client `Ping` frames; you can also send server pings via `socket.send(WsMessage::Ping(b"hb".to_vec())).await` or `ws.broadcast(WsMessage::Ping(vec![])).await`.
- **Graceful close:** `socket.close().await` or `ws.send_to(&id, WsMessage::Close).await`.
- **Typed query params on handshake:** `let q: MyQuery = socket.query()?;` (same `serde_qs` parser as `req.query()`).

---

## Deploying `wss://` Behind Nginx / Caddy / Reverse Proxies

In production, terminate TLS (`https://` and `wss://`) at your reverse proxy (Nginx, Caddy, Cloudflare, AWS ALB) and proxy HTTP/1.1 upgrades to Nitrox on port `3000`.

### Nginx Configuration
```nginx
location /ws/ {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "Upgrade";
    proxy_set_header Host $host;
    proxy_read_timeout 3600s;
}
```

### Caddy Configuration
Caddy handles TLS (`wss://`) and WebSocket header forwarding automatically with zero extra directives:
```caddyfile
api.example.com {
    reverse_proxy 127.0.0.1:3000
}
```

---

## Production & Concurrency Best Practices

1. **Bounded backpressure (`attach` vs `attach_with_capacity`):**
   `socket.attach(&ws)` uses a bounded `mpsc::channel(64)` so slow clients cannot cause unbounded memory growth. Use `socket.attach_with_capacity(&ws, 256)` for high-burst feeds.
2. **Never hold a `RwLock` / `Mutex` guard across `.await`:**
   When reading a `user_id -> ConnectionId` map in `AppState`, clone the `ConnectionId` and drop the read lock *before* calling `.await`:
   ```rust
   let conn_id = req.state.user_connections.read().get(user_id).cloned();
   if let Some(id) = conn_id {
       req.state.ws.send_to(&id, WsMessage::Text("hi".into())).await;
   }
   ```
3. **Do not wrap `WsServer` in `Mutex<WsServer>`:**
   `WsServer` is already thread-safe (`Arc<RwLock<...>>` internally) and `Clone`.
