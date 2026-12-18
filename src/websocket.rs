//! WebSocket Support Module
//!
//! Provides native HTTP->WebSocket upgrade handling (`app.ws` / `router.ws` powered
//! by `tokio-tungstenite`), live [`WebSocket`] sessions, [`WsServer`] connection/room
//! registries, [`WsRoom`], and [`WsMessage`].

use crate::error::{Error, Result};
use crate::request::Request;
use crate::response::Response;

use futures::{SinkExt, StreamExt};
use hyper::http::Extensions;
use hyper::{HeaderMap, Uri};
use hyper_util::rt::TokioIo;
use parking_lot::{Mutex as SyncMutex, RwLock};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

/// WebSocket connection ID
pub type ConnectionId = String;

/// WebSocket message types
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

/// WebSocket connection handler trait
pub trait WsHandler: Send + Sync {
    /// Called when a new connection is established
    fn on_open(&self, conn_id: &ConnectionId);

    /// Called when a message is received
    fn on_message(&self, conn_id: &ConnectionId, message: WsMessage);

    /// Called when a connection is closed
    fn on_close(&self, conn_id: &ConnectionId);

    /// Called when an error occurs
    fn on_error(&self, conn_id: &ConnectionId, error: String);
}

/// WebSocket room for group messaging
#[derive(Debug, Clone)]
pub struct WsRoom {
    name: String,
    members: Arc<RwLock<Vec<ConnectionId>>>,
}

impl WsRoom {
    /// Create a new room
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            members: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Join the room
    pub fn join(&self, conn_id: ConnectionId) {
        let mut members = self.members.write();
        if !members.contains(&conn_id) {
            members.push(conn_id);
        }
    }

    /// Leave the room
    pub fn leave(&self, conn_id: &ConnectionId) {
        let mut members = self.members.write();
        members.retain(|id| id != conn_id);
    }

    /// Get all members
    pub fn members(&self) -> Vec<ConnectionId> {
        self.members.read().clone()
    }

    /// Get room name
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get member count
    pub fn count(&self) -> usize {
        self.members.read().len()
    }
}

/// WebSocket server for managing connections
#[derive(Clone)]
pub struct WsServer {
    connections: Arc<RwLock<HashMap<ConnectionId, mpsc::Sender<WsMessage>>>>,
    rooms: Arc<RwLock<HashMap<String, WsRoom>>>,
}

impl WsServer {
    /// Create a new WebSocket server
    pub fn new() -> Self {
        Self {
            connections: Arc::new(RwLock::new(HashMap::new())),
            rooms: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a new connection
    pub fn register(&self, conn_id: ConnectionId, sender: mpsc::Sender<WsMessage>) {
        let mut connections = self.connections.write();
        connections.insert(conn_id, sender);
    }

    /// Unregister a connection
    pub fn unregister(&self, conn_id: &ConnectionId) {
        let mut connections = self.connections.write();
        connections.remove(conn_id);

        // Remove from all rooms
        let rooms = self.rooms.read();
        for room in rooms.values() {
            room.leave(conn_id);
        }
    }

    /// Send message to a specific connection
    pub async fn send_to(&self, conn_id: &ConnectionId, message: WsMessage) -> bool {
        let sender = {
            let connections = self.connections.read();
            connections.get(conn_id).cloned()
        };
        if let Some(sender) = sender {
            sender.send(message).await.is_ok()
        } else {
            false
        }
    }

    /// Broadcast message to all connections
    pub async fn broadcast(&self, message: WsMessage) {
        let senders: Vec<_> = {
            let connections = self.connections.read();
            connections.values().cloned().collect()
        };
        for sender in senders {
            let _ = sender.send(message.clone()).await;
        }
    }

    /// Broadcast to a specific room
    pub async fn broadcast_to_room(&self, room_name: &str, message: WsMessage) {
        let senders: Vec<_> = {
            let rooms = self.rooms.read();
            if let Some(room) = rooms.get(room_name) {
                let members = room.members();
                let connections = self.connections.read();
                members
                    .into_iter()
                    .filter_map(|member_id| connections.get(&member_id).cloned())
                    .collect()
            } else {
                Vec::new()
            }
        };

        for sender in senders {
            let _ = sender.send(message.clone()).await;
        }
    }
    pub fn room(&self, name: &str) -> WsRoom {
        let mut rooms = self.rooms.write();
        rooms
            .entry(name.to_string())
            .or_insert_with(|| WsRoom::new(name))
            .clone()
    }

    /// Join a room
    pub fn join_room(&self, room_name: &str, conn_id: ConnectionId) {
        let room = self.room(room_name);
        room.join(conn_id);
    }

    /// Leave a room
    pub fn leave_room(&self, room_name: &str, conn_id: &ConnectionId) {
        let rooms = self.rooms.read();
        if let Some(room) = rooms.get(room_name) {
            room.leave(conn_id);
        }
    }

    /// Get connection count
    pub fn connection_count(&self) -> usize {
        self.connections.read().len()
    }

    /// Get all connection IDs
    pub fn connections(&self) -> Vec<ConnectionId> {
        self.connections.read().keys().cloned().collect()
    }
}

impl Default for WsServer {
    fn default() -> Self {
        Self::new()
    }
}

/// WebSocket configuration
#[derive(Debug, Clone)]
pub struct WsConfig {
    /// Maximum message size in bytes
    pub max_message_size: usize,
    /// Ping interval in seconds
    pub ping_interval: u64,
    /// Connection timeout in seconds
    pub timeout: u64,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_message_size: 64 * 1024, // 64KB
            ping_interval: 30,
            timeout: 60,
        }
    }
}

type UpgradedIo = TokioIo<hyper::upgrade::Upgraded>;
type WsSink = futures::stream::SplitSink<WebSocketStream<UpgradedIo>, Message>;
type WsStream = futures::stream::SplitStream<WebSocketStream<UpgradedIo>>;

fn to_tungstenite_message(msg: WsMessage) -> Message {
    match msg {
        WsMessage::Text(text) => Message::Text(text.into()),
        WsMessage::Binary(bytes) => Message::Binary(bytes.into()),
        WsMessage::Ping(bytes) => Message::Ping(bytes.into()),
        WsMessage::Pong(bytes) => Message::Pong(bytes.into()),
        WsMessage::Close => Message::Close(None),
    }
}

fn from_tungstenite_message(msg: Message) -> Option<WsMessage> {
    match msg {
        Message::Text(text) => Some(WsMessage::Text(text.to_string())),
        Message::Binary(bytes) => Some(WsMessage::Binary(bytes.to_vec())),
        Message::Ping(bytes) => Some(WsMessage::Ping(bytes.to_vec())),
        Message::Pong(bytes) => Some(WsMessage::Pong(bytes.to_vec())),
        Message::Close(_) => Some(WsMessage::Close),
        Message::Frame(_) => None,
    }
}

/// Active WebSocket connection passed to `app.ws(...)` and `router.ws(...)` handlers.
///
/// Provides Express-like ergonomics with shared `socket.state`, route parameters,
/// typed query extraction, middleware extensions (`socket.must_get::<T>()`),
/// `recv()` / `send()` / `send_json()`, and seamless `WsServer` room attachment
/// with automatic cleanup on disconnect.
pub struct WebSocket<S = ()> {
    id: ConnectionId,
    uri: Uri,
    headers: HeaderMap,
    params: HashMap<String, String>,
    query: HashMap<String, String>,
    remote_addr: SocketAddr,
    /// Shared application state wrapped in an [`Arc`] (same as `req.state`).
    pub state: Arc<S>,
    extensions: Extensions,
    sink: Arc<Mutex<WsSink>>,
    stream: WsStream,
    attached: SyncMutex<Vec<(WsServer, AbortHandle)>>,
}

impl<S> WebSocket<S> {
    /// Unique connection ID assigned to this WebSocket session.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Borrow shared application state.
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Handshake URI.
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    /// Handshake path (e.g. `"/ws/chat"`).
    pub fn path(&self) -> &str {
        self.uri.path()
    }

    /// Handshake HTTP headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Lookup a single handshake header value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Extract Bearer token from the handshake `Authorization` header.
    pub fn bearer_token(&self) -> Option<&str> {
        self.header("authorization")
            .filter(|auth| auth.starts_with("Bearer "))
            .map(|auth| &auth[7..])
    }

    /// Remote client socket address.
    pub fn remote_addr(&self) -> SocketAddr {
        self.remote_addr
    }

    /// Matched URL route parameters (e.g. `:room`).
    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }

    /// Lookup a single route parameter (e.g. `socket.param("room")`).
    pub fn param(&self, name: &str) -> Option<&String> {
        self.params.get(name)
    }

    /// Parse handshake query parameters into a typed struct via `serde_qs`.
    pub fn query<T: DeserializeOwned>(&self) -> Result<T> {
        let raw = self.uri.query().unwrap_or("");
        serde_qs::from_str(raw)
            .map_err(|e| Error::ParseError(format!("Query parse error: {}", e)))
    }

    /// Lookup a single handshake query parameter.
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(|s| s.as_str())
    }

    /// All parsed handshake query parameters as a key-value map.
    pub fn query_map(&self) -> &HashMap<String, String> {
        &self.query
    }

    /// Retrieve optional custom data attached by handshake middlewares (`req.set(...)`).
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Retrieve mandatory custom data attached by handshake middlewares (`req.set(...)`).
    #[track_caller]
    pub fn must_get<T: Send + Sync + 'static>(&self) -> &T {
        let path = self.path().to_string();
        self.get::<T>().unwrap_or_else(|| {
            panic!(
                "\n[Nitrox Error] Missing WebSocket extension `{}` on route `WS {}`.\n\
                 Hint: Did you forget to attach the middleware (e.g. `ws_with`) that calls `req.set(...)`?\n",
                std::any::type_name::<T>(),
                path
            )
        })
    }

    /// Register this socket into a [`WsServer`] hub with a bounded outbound queue (capacity 64).
    ///
    /// Automatically unregisters from `server` and leaves all rooms when this [`WebSocket`] drops.
    pub fn attach(&self, server: &WsServer) {
        self.attach_with_capacity(server, 64);
    }

    /// Register this socket into a [`WsServer`] hub with a custom bounded channel capacity.
    ///
    /// Automatically unregisters from `server` and leaves all rooms when this [`WebSocket`] drops.
    pub fn attach_with_capacity(&self, server: &WsServer, capacity: usize) {
        let (tx, mut rx) = mpsc::channel::<WsMessage>(capacity.max(1));
        server.register(self.id.clone(), tx);

        let sink = Arc::clone(&self.sink);
        let join = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let is_close = matches!(msg, WsMessage::Close);
                let frame = to_tungstenite_message(msg);
                let mut guard = sink.lock().await;
                if guard.send(frame).await.is_err() || is_close {
                    break;
                }
            }
        });

        self.attached.lock().push((server.clone(), join.abort_handle()));
    }

    /// Receive the next [`WsMessage`] from the client.
    ///
    /// Returns `None` once the client closes the connection or an unrecoverable socket error occurs.
    pub async fn recv(&mut self) -> Option<WsMessage> {
        loop {
            match self.stream.next().await {
                Some(Ok(msg)) => {
                    if let Some(ws_msg) = from_tungstenite_message(msg) {
                        return Some(ws_msg);
                    }
                }
                Some(Err(e)) => {
                    tracing::debug!(conn_id = %self.id, error = %e, "WebSocket read closed");
                    return None;
                }
                None => return None,
            }
        }
    }

    /// Send a [`WsMessage`] directly to this client.
    pub async fn send(&self, msg: WsMessage) -> bool {
        let frame = to_tungstenite_message(msg);
        let mut guard = self.sink.lock().await;
        guard.send(frame).await.is_ok()
    }

    /// Send a UTF-8 text message directly to this client.
    pub async fn send_text(&self, text: impl Into<String>) -> bool {
        self.send(WsMessage::Text(text.into())).await
    }

    /// Send a binary frame directly to this client.
    pub async fn send_binary(&self, data: impl Into<Vec<u8>>) -> bool {
        self.send(WsMessage::Binary(data.into())).await
    }

    /// Serialize any `Serialize` value to JSON and send it as a text frame.
    pub async fn send_json<T: Serialize>(&self, data: &T) -> Result<bool> {
        let text = serde_json::to_string(data)?;
        Ok(self.send(WsMessage::Text(text)).await)
    }

    /// Send a WebSocket Close frame to this client.
    pub async fn close(&self) -> bool {
        let mut guard = self.sink.lock().await;
        guard.send(Message::Close(None)).await.is_ok()
    }
}

impl<S> Drop for WebSocket<S> {
    fn drop(&mut self) {
        let entries = std::mem::take(&mut *self.attached.lock());
        for (server, abort_handle) in entries {
            abort_handle.abort();
            server.unregister(&self.id);
        }
    }
}

/// Upgrade an incoming HTTP `Request<S>` to a native WebSocket session backed by
/// `hyper::upgrade::on` and `tokio-tungstenite`.
pub(crate) fn upgrade_request<S, F, Fut>(
    mut req: Request<S>,
    handler: F,
    config: WsConfig,
) -> Response
where
    S: Send + Sync + 'static,
    F: Fn(WebSocket<S>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let is_ws_upgrade = req
        .header("upgrade")
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);
    let has_upgrade_conn = req
        .header("connection")
        .map(|v| {
            v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
        })
        .unwrap_or(false);
    let Some(ws_key) = req.header("sec-websocket-key").map(str::to_owned) else {
        return Response::new()
            .status(426)
            .header("upgrade", "websocket")
            .json(serde_json::json!({ "error": "WebSocket upgrade required" }));
    };

    if !is_ws_upgrade || !has_upgrade_conn {
        return Response::new()
            .status(426)
            .header("upgrade", "websocket")
            .json(serde_json::json!({ "error": "WebSocket upgrade required" }));
    }

    let Some(on_upgrade) = req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
        return Response::new()
            .status(400)
            .json(serde_json::json!({ "error": "HTTP connection does not support upgrades" }));
    };

    let accept_key = derive_accept_key(ws_key.as_bytes());
    let (uri, headers, params, query, remote_addr, state, extensions) = req.into_ws_parts();
    let conn_id = uuid::Uuid::new_v4().to_string();

    tokio::spawn(async move {
        let upgraded = match on_upgrade.await {
            Ok(u) => u,
            Err(e) => {
                tracing::warn!(conn_id = %conn_id, error = %e, "WebSocket upgrade failed");
                return;
            }
        };

        let mut ws_cfg = WebSocketConfig::default();
        ws_cfg.max_message_size = Some(config.max_message_size);
        ws_cfg.max_frame_size = Some(config.max_message_size);

        let io = TokioIo::new(upgraded);
        let ws_stream = WebSocketStream::from_raw_socket(io, Role::Server, Some(ws_cfg)).await;
        let (sink, stream) = ws_stream.split();

        let socket = WebSocket {
            id: conn_id,
            uri,
            headers,
            params,
            query,
            remote_addr,
            state,
            extensions,
            sink: Arc::new(Mutex::new(sink)),
            stream,
            attached: SyncMutex::new(Vec::new()),
        };

        handler(socket).await;
    });

    Response::new()
        .status(101)
        .header("upgrade", "websocket")
        .header("connection", "Upgrade")
        .header("sec-websocket-accept", &accept_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn test_register_send_to_and_broadcast() {
        let ws = WsServer::new();
        let (tx1, mut rx1) = mpsc::channel(8);
        let (tx2, mut rx2) = mpsc::channel(8);

        ws.register("c1".to_string(), tx1);
        ws.register("c2".to_string(), tx2);
        assert_eq!(ws.connection_count(), 2);

        // Direct 1-to-1 delivery
        assert!(ws.send_to(&"c1".to_string(), WsMessage::Text("hi c1".into())).await);
        assert!(!ws.send_to(&"missing".to_string(), WsMessage::Text("nope".into())).await);

        match rx1.recv().await.unwrap() {
            WsMessage::Text(t) => assert_eq!(t, "hi c1"),
            other => panic!("Unexpected frame: {:?}", other),
        }

        // Global broadcast reaches all registered clients
        ws.broadcast(WsMessage::Text("global".into())).await;
        match rx1.recv().await.unwrap() {
            WsMessage::Text(t) => assert_eq!(t, "global"),
            other => panic!("Unexpected frame: {:?}", other),
        }
        match rx2.recv().await.unwrap() {
            WsMessage::Text(t) => assert_eq!(t, "global"),
            other => panic!("Unexpected frame: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_rooms_broadcast_and_unregister_cleanup() {
        let ws = WsServer::new();
        let (tx1, mut rx1) = mpsc::channel(8);
        let (tx2, mut rx2) = mpsc::channel(8);

        ws.register("c1".to_string(), tx1);
        ws.register("c2".to_string(), tx2);

        ws.join_room("lobby", "c1".to_string());
        ws.join_room("lobby", "c2".to_string());
        ws.join_room("vip", "c2".to_string());

        assert_eq!(ws.room("lobby").count(), 2);
        assert_eq!(ws.room("vip").count(), 1);

        ws.broadcast_to_room("vip", WsMessage::Text("vip only".into())).await;
        assert!(rx1.try_recv().is_err());
        match rx2.recv().await.unwrap() {
            WsMessage::Text(t) => assert_eq!(t, "vip only"),
            other => panic!("Unexpected frame: {:?}", other),
        }

        // Unregistering c2 removes it from connections and from all rooms
        ws.unregister(&"c2".to_string());
        assert_eq!(ws.connection_count(), 1);
        assert_eq!(ws.room("lobby").count(), 1);
        assert_eq!(ws.room("vip").count(), 0);

        ws.leave_room("lobby", &"c1".to_string());
        assert_eq!(ws.room("lobby").count(), 0);
    }

    #[test]
    fn test_ws_config_and_handler_trait() {
        let cfg = WsConfig::default();
        assert_eq!(cfg.max_message_size, 64 * 1024);
        assert_eq!(cfg.ping_interval, 30);
        assert_eq!(cfg.timeout, 60);

        struct CounterHandler(AtomicUsize);
        impl WsHandler for CounterHandler {
            fn on_open(&self, _: &ConnectionId) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn on_message(&self, _: &ConnectionId, _: WsMessage) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn on_close(&self, _: &ConnectionId) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn on_error(&self, _: &ConnectionId, _: String) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let handler = CounterHandler(AtomicUsize::new(0));
        let id = "c1".to_string();
        handler.on_open(&id);
        handler.on_message(&id, WsMessage::Text("ping".into()));
        handler.on_error(&id, "err".into());
        handler.on_close(&id);
        assert_eq!(handler.0.load(Ordering::SeqCst), 4);
    }
}
