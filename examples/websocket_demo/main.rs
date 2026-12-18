//! WebSocket Scenarios Example (Native `app.ws` + `tokio-tungstenite` + `WsServer`)
//!
//! Run with:
//! ```bash
//! cargo run --example websocket_demo
//! ```
//! Then open http://localhost:3000 in your browser to test live browser WebSockets
//! (`ws://localhost:3000/ws/...`) across every scenario on the same port as HTTP:
//! - `/ws/echo` — Basic echo + JSON greeting + binary echo
//! - `/ws/chat/:room` — Multi-room chat powered by `WsServer` & `WsRoom` with auto-cleanup
//! - `/ws/private?token=secret-token&user=alice` — Authenticated handshake middleware + `must_get`
//! - `POST /api/broadcast` — HTTP endpoint broadcasting to all connected WebSocket clients
//! - `POST /api/rooms/:room/send` — HTTP endpoint pushing to a specific room
//! - `POST /api/users/:user_id/notify` — Direct 1-to-1 push via `ws.send_to`
//! - `GET /api/stats` — Live connection and room membership inspection

use nitrox::prelude::*;
use nitrox::websocket::ConnectionId;
use parking_lot::RwLock;
use std::collections::HashMap;

#[derive(Clone, Debug)]
struct WsAuthUser {
    user_id: String,
    role: String,
}

struct WsAppState {
    ws: WsServer,
    /// Maps logical user IDs (e.g. "alice") to their active WebSocket ConnectionId.
    user_connections: RwLock<HashMap<String, ConnectionId>>,
}

#[derive(Deserialize)]
struct MessageDto {
    message: String,
}

/// Handshake middleware running BEFORE `101 Switching Protocols`.
/// Rejects unauthorized clients with HTTP 401 before any WebSocket upgrade occurs.
async fn require_ws_auth(
    mut req: Request<WsAppState>,
    res: Response,
    next: Next<WsAppState>,
) -> Response {
    let token = req
        .bearer_token()
        .or_else(|| req.query_param("token"));

    if token != Some("secret-token") {
        return res
            .status(401)
            .json(json!({ "error": "Unauthorized WebSocket handshake" }));
    }

    let user_id = req.query_param("user").unwrap_or("alice").to_string();
    req.set(WsAuthUser {
        user_id,
        role: "member".to_string(),
    });

    next(req, res).await
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();

    let app = Nitrox::with_state(WsAppState {
        ws: WsServer::new(),
        user_connections: RwLock::new(HashMap::new()),
    });

    app.use_middleware(logger());
    app.use_middleware(cors("*"));

    // Interactive browser dashboard with real `new WebSocket(...)` client
    app.get("/", |_req, res| async move { res.html(DASHBOARD_HTML) });

    // Scenario 1: Simple Echo & JSON WebSocket (no manual upgrade code needed)
    app.ws("/ws/echo", |mut socket| async move {
        let _ = socket
            .send_json(&json!({
                "type": "welcome",
                "conn_id": socket.id(),
                "message": "Connected to /ws/echo"
            }))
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

    // Scenario 2: Multi-Room Real-Time Chat (`WsServer` + `WsRoom` + automatic Drop cleanup)
    app.ws("/ws/chat/:room", |mut socket| async move {
        let room = socket
            .param("room")
            .cloned()
            .unwrap_or_else(|| "lobby".to_string());
        let username = socket
            .query_param("user")
            .unwrap_or("guest")
            .to_string();

        // Register outbound queue in WsServer (auto-unregisters & leaves all rooms on disconnect)
        socket.attach(&socket.state.ws);
        socket.state.ws.join_room(&room, socket.id().to_string());

        let _ = socket
            .send_json(&json!({
                "type": "system",
                "room": room,
                "conn_id": socket.id(),
                "members": socket.state.ws.room(&room).count(),
            }))
            .await;

        socket
            .state
            .ws
            .broadcast_to_room(
                &room,
                WsMessage::Text(format!("[{}] {} joined the room", room, username)),
            )
            .await;

        while let Some(msg) = socket.recv().await {
            match msg {
                WsMessage::Text(text) => {
                    // Support simple chat commands like `/join sports`
                    if let Some(next_room) = text.strip_prefix("/join ") {
                        let next_room = next_room.trim().to_string();
                        socket.state.ws.join_room(&next_room, socket.id().to_string());
                        let _ = socket
                            .send_text(format!("Joined room '{}'", next_room))
                            .await;
                    } else {
                        socket
                            .state
                            .ws
                            .broadcast_to_room(
                                &room,
                                WsMessage::Text(format!("[{}] {}: {}", room, username, text)),
                            )
                            .await;
                    }
                }
                WsMessage::Close => break,
                _ => {}
            }
        }
        // `socket` drops here -> forwarder aborted and `ws.unregister(id)` runs automatically!
    });

    // Scenario 3: Authenticated WebSocket with route middleware (`ws_with`) & 1-to-1 user index
    app.ws_with("/ws/private", require_ws_auth, |mut socket| async move {
        let user = socket.must_get::<WsAuthUser>().clone();
        let conn_id = socket.id().to_string();

        socket.attach(&socket.state.ws);
        socket
            .state
            .user_connections
            .write()
            .insert(user.user_id.clone(), conn_id.clone());

        let _ = socket
            .send_json(&json!({
                "type": "authenticated",
                "user_id": user.user_id,
                "role": user.role,
                "conn_id": conn_id,
            }))
            .await;

        while let Some(msg) = socket.recv().await {
            match msg {
                WsMessage::Text(text) => {
                    let _ = socket
                        .send_text(format!("[private:{}] {}", user.user_id, text))
                        .await;
                }
                WsMessage::Close => break,
                _ => {}
            }
        }

        // Remove user index if this connection is still the active session for user_id
        let mut index = socket.state.user_connections.write();
        if index.get(&user.user_id).map(String::as_str) == Some(socket.id()) {
            index.remove(&user.user_id);
        }
    });

    // Scenario 4: HTTP REST routes pushing real-time messages to live WebSocket clients
    app.post("/api/broadcast", |req, res| async move {
        let dto: MessageDto = req.json()?;
        req.state
            .ws
            .broadcast(WsMessage::Text(format!("[GLOBAL] {}", dto.message)))
            .await;

        Ok(res.json(json!({
            "sent": true,
            "recipients": req.state.ws.connection_count(),
        })))
    });

    app.post("/api/rooms/:room/send", |req, res| async move {
        let room = req.param("room").or_nitrox_error(400)?.clone();
        let dto: MessageDto = req.json()?;

        req.state
            .ws
            .broadcast_to_room(
                &room,
                WsMessage::Text(format!("[HTTP -> {}] {}", room, dto.message)),
            )
            .await;

        Ok(res.json(json!({
            "room": room,
            "recipients": req.state.ws.room(&room).count(),
        })))
    });

    app.post("/api/users/:user_id/notify", |req, res| async move {
        let user_id = req.param("user_id").or_nitrox_error(400)?;
        let dto: MessageDto = req.json()?;

        let conn_id = req
            .state
            .user_connections
            .read()
            .get(user_id)
            .cloned()
            .or_nitrox_error_message(404, "User has no active private WebSocket session")?;

        let delivered = req
            .state
            .ws
            .send_to(&conn_id, WsMessage::Text(format!("[DM] {}", dto.message)))
            .await;

        Ok(res.json(json!({
            "user_id": user_id,
            "conn_id": conn_id,
            "delivered": delivered,
        })))
    });

    app.get("/api/stats", |req, res| async move {
        res.json(json!({
            "connection_count": req.state.ws.connection_count(),
            "connections": req.state.ws.connections(),
            "rooms": {
                "lobby": req.state.ws.room("lobby").members(),
                "sports": req.state.ws.room("sports").members(),
                "vip": req.state.ws.room("vip").members(),
            },
        }))
    });

    println!("HTTP + WebSocket server running at http://localhost:3000 (ws://localhost:3000/ws/...)");
    app.listen(3000).await
}

const DASHBOARD_HTML: &str = r#"<!DOCTYPE html>
<html>
<head>
  <title>Nitrox Live WebSocket Demo</title>
  <style>
    body { font-family: system-ui, sans-serif; max-width: 920px; margin: 32px auto; padding: 0 16px; background: #111827; color: #f3f4f6; }
    h1 { color: #fb923c; }
    .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 16px; margin-bottom: 16px; }
    .card { background: #1f2937; padding: 16px; border-radius: 8px; }
    input, select, button { padding: 8px 12px; margin: 4px 0; border-radius: 6px; border: 1px solid #374151; }
    input, select { background: #111827; color: #f9fafb; width: 92%; }
    button { background: #ea580c; color: white; border: none; cursor: pointer; }
    button.secondary { background: #374151; }
    pre { background: #030712; padding: 12px; border-radius: 6px; overflow-x: auto; height: 240px; }
  </style>
</head>
<body>
  <h1>Nitrox Native WebSockets (`ws://` / `wss://`)</h1>
  <p>Open two browser tabs to test real-time rooms, auth handshakes, and HTTP->WS broadcasts on port 3000.</p>
  <div class="grid">
    <div class="card">
      <h3>1. Connect Browser WebSocket</h3>
      <select id="endpoint">
        <option value="/ws/chat/lobby?user=alice">/ws/chat/lobby?user=alice</option>
        <option value="/ws/echo">/ws/echo</option>
        <option value="/ws/private?token=secret-token&user=alice">/ws/private (valid token)</option>
        <option value="/ws/private?token=wrong">/ws/private (401 rejected)</option>
      </select>
      <button onclick="connectWs()">Connect</button>
      <button class="secondary" onclick="disconnectWs()">Disconnect</button>
      <input id="wsInput" value="Hello from browser!" placeholder="Message..." />
      <button onclick="sendWs()">Send Frame</button>
    </div>
    <div class="card">
      <h3>2. Trigger Push From HTTP API</h3>
      <input id="roomName" value="lobby" placeholder="room" />
      <input id="httpMsg" value="Breaking update from REST API!" />
      <button onclick="pushRoom()">POST /api/rooms/:room/send</button>
      <button onclick="pushGlobal()">POST /api/broadcast</button>
      <button class="secondary" onclick="pushDm()">POST /api/users/alice/notify</button>
    </div>
  </div>
  <h3>Socket Output <button class="secondary" onclick="fetchStats()">Check /api/stats</button></h3>
  <pre id="log"></pre>
  <script>
    let sock = null;
    function append(line) {
      log.textContent += new Date().toLocaleTimeString() + '  ' + line + '\n';
      log.scrollTop = log.scrollHeight;
    }
    function connectWs() {
      if (sock) sock.close();
      const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
      const url = proto + location.host + endpoint.value;
      append('Connecting to ' + url);
      sock = new WebSocket(url);
      sock.onopen = () => append('CONNECTED');
      sock.onmessage = (e) => append('RECV: ' + e.data);
      sock.onerror = () => append('ERROR (check status / auth)');
      sock.onclose = (e) => append('CLOSED (code=' + e.code + ')');
    }
    function disconnectWs() { if (sock) sock.close(); }
    function sendWs() { if (sock && sock.readyState === 1) sock.send(wsInput.value); }
    async function pushRoom() {
      await fetch('/api/rooms/' + roomName.value + '/send', {
        method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ message: httpMsg.value })
      });
    }
    async function pushGlobal() {
      await fetch('/api/broadcast', {
        method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ message: httpMsg.value })
      });
    }
    async function pushDm() {
      const r = await fetch('/api/users/alice/notify', {
        method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ message: httpMsg.value })
      });
      append('DM HTTP status: ' + r.status);
    }
    async function fetchStats() {
      const r = await fetch('/api/stats');
      append('STATS: ' + JSON.stringify(await r.json()));
    }
  </script>
</body>
</html>
"#;
