use nitrox::prelude::*;
use nitrox::upload::parse_multipart;

#[tokio::test]
async fn test_param_matching_direct() {
    let mut router = Router::new();
    router.get("/users/:id", |req, res| async move {
        let id = req.param("id").cloned().unwrap_or_default();
        res.json(json!({ "user_id": id }))
    });

    let (handler, params) = router
        .find_route(&hyper::Method::GET, "/users/42")
        .expect("Route with :id must match");

    assert_eq!(params.get("id"), Some(&"42".to_string()));
    let _ = handler;
}

#[tokio::test]
async fn test_multipart_binary_safe() {
    let boundary = "---------------------------974767299852498929531610575";
    let binary_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF, 0xFE,
    ];

    let mut body = Vec::new();
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"test.png\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: image/png\r\n\r\n");
    body.extend_from_slice(&binary_bytes);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());

    let fields = parse_multipart(&body, boundary).expect("Should parse multipart");
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name, "file");
    assert_eq!(fields[0].filename, Some("test.png".to_string()));
    assert_eq!(fields[0].data, binary_bytes);
}

#[tokio::test]
async fn test_upload_filename_traversal_sanitized() {
    let uploader = Uploader::new(
        UploadConfig::new()
            .keep_original_name()
            .destination("./test_uploads"),
    );

    let malicious_filename = "../../../etc/cron.d/malicious";
    let file = uploader
        .upload_single("file", vec![1, 2, 3], malicious_filename, "text/plain")
        .await
        .expect("Upload should sanitize filename");

    assert_eq!(file.filename, "malicious");
    assert!(!file.filename.contains(".."));
    assert!(!file.filename.contains('/'));
    assert!(!file.filename.contains('\\'));

    // Clean up
    let _ = tokio::fs::remove_dir_all("./test_uploads").await;
}


#[tokio::test]
async fn test_state_direct_access_and_router() {
    #[derive(Clone)]
    struct MockRedis {
        connected: bool,
    }

    struct TestAppState {
        redis: MockRedis,
        env: String,
    }

    let mut router = Router::<TestAppState>::with_state();
    router.get("/info", |req, res| async move {
        let redis_status = req.state.redis.connected;
        let env = &req.state.env;
        res.json(json!({
            "redis": redis_status,
            "env": env
        }))
    });

    let (handler, _params) = router
        .find_route(&hyper::Method::GET, "/info")
        .expect("Route /info should match");

    let _ = handler;
}

#[tokio::test]
async fn test_app_with_state_instantiation() {
    struct CustomState {
        counter: std::sync::atomic::AtomicUsize,
        service_name: String,
    }

    let state = CustomState {
        counter: std::sync::atomic::AtomicUsize::new(42),
        service_name: "payment-gateway".to_string(),
    };

    let app = Nitrox::with_state(state);
    assert_eq!(app.state().service_name, "payment-gateway");
    assert_eq!(app.state().counter.load(std::sync::atomic::Ordering::SeqCst), 42);

    app.get("/status", |req, res| async move {
        let count = req.state.counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        res.json(json!({ "count": count, "service": req.state.service_name }))
    });
}

#[tokio::test]
async fn test_middleware_hierarchy_and_fifo_ordering() {
    use std::sync::Arc;

    struct OrderTracker {
        steps: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    }

    let tracker = OrderTracker {
        steps: Arc::new(parking_lot::Mutex::new(Vec::new())),
    };

    let mut router = Router::<OrderTracker>::with_state();

    // 1. Multiple router-level middlewares registered in sequence
    let steps_r1 = Arc::clone(&tracker.steps);
    router.use_middleware(move |req, res, next| {
        let steps = Arc::clone(&steps_r1);
        async move {
            steps.lock().push("router_mw1_enter");
            let res = next(req, res).await;
            steps.lock().push("router_mw1_exit");
            res
        }
    });

    let steps_r2 = Arc::clone(&tracker.steps);
    router.use_middleware(move |req, res, next| {
        let steps = Arc::clone(&steps_r2);
        async move {
            steps.lock().push("router_mw2_enter");
            let res = next(req, res).await;
            steps.lock().push("router_mw2_exit");
            res
        }
    });

    // 2. Route-level middlewares in tuple: (route_mw1, route_mw2)
    let steps_route1 = Arc::clone(&tracker.steps);
    let route_mw1 = move |req, res, next: Next<OrderTracker>| {
        let steps = Arc::clone(&steps_route1);
        async move {
            steps.lock().push("route_mw1_enter");
            let res = next(req, res).await;
            steps.lock().push("route_mw1_exit");
            res
        }
    };

    let steps_route2 = Arc::clone(&tracker.steps);
    let route_mw2 = move |req, res, next: Next<OrderTracker>| {
        let steps = Arc::clone(&steps_route2);
        async move {
            steps.lock().push("route_mw2_enter");
            let res = next(req, res).await;
            steps.lock().push("route_mw2_exit");
            res
        }
    };

    // 3. Register route with get_with using inline closure without type annotations:
    router.get_with("/protected", (route_mw1, route_mw2), |req, res| async move {
        req.state.steps.lock().push("handler");
        res.send("success")
    });

    let steps_final = Arc::clone(&tracker.steps);

    // Look up route
    let (handler, _params) = router
        .find_route(&hyper::Method::GET, "/protected")
        .expect("Route /protected must be found");

    // Execute handler
    let req = Request::mock(hyper::Method::GET, "/protected", Arc::new(tracker));

    let res = Response::new();
    let response = handler(req, res).await;
    assert_eq!(response.get_status(), hyper::StatusCode::OK);

    // Verify exact FIFO execution order and LIFO unwinding
    let expected = vec![
        "router_mw1_enter",
        "router_mw2_enter",
        "route_mw1_enter",
        "route_mw2_enter",
        "handler",
        "route_mw2_exit",
        "route_mw1_exit",
        "router_mw2_exit",
        "router_mw1_exit",
    ];
    assert_eq!(*steps_final.lock(), expected);
}

#[tokio::test]
async fn test_middleware_short_circuiting() {
    use std::sync::Arc;

    let mut router = Router::<()>::new();

    // Failing auth guard that returns 401 without calling next()
    let auth_guard_reject = |_req: Request<()>, res: Response, _next: Next<()>| async move {
        res.status(401).send("Unauthorized")
    };

    let handler_executed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let executed_clone = Arc::clone(&handler_executed);

    router.get_with("/secure", auth_guard_reject, move |_req, res| {
        let flag = Arc::clone(&executed_clone);
        async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            res.send("should not be reached")
        }
    });

    let (handler, _params) = router
        .find_route(&hyper::Method::GET, "/secure")
        .expect("Route /secure must be found");

    let req = Request::mock_stateless(hyper::Method::GET, "/secure");

    let res = Response::new();
    let response = handler(req, res).await;

    // Status must be 401 Unauthorized
    assert_eq!(response.get_status(), hyper::StatusCode::UNAUTHORIZED);
    // Handler must never have executed!
    assert_eq!(handler_executed.load(std::sync::atomic::Ordering::SeqCst), false);
}

#[tokio::test]
async fn test_custom_data_propagation_and_cross_route_isolation() {
    #[derive(Debug, Clone, PartialEq)]
    struct AuthUser {
        id: u64,
        username: String,
    }

    #[derive(Debug, Clone, PartialEq)]
    struct AuditLog {
        action: String,
    }

    let mut router = Router::<()>::new();

    // Middleware 1: authenticates and sets AuthUser
    let auth_mw = |mut req: Request<()>, res: Response, next: Next<()>| async move {
        req.set(AuthUser {
            id: 101,
            username: "alice".to_string(),
        });
        next(req, res).await
    };

    // Middleware 2: downstream in chain, inspects AuthUser and sets AuditLog
    let audit_mw = |mut req: Request<()>, res: Response, next: Next<()>| async move {
        let user = req.must_get::<AuthUser>();
        assert_eq!(user.id, 101);
        req.set_custom_data(AuditLog {
            action: format!("audited:{}", user.username),
        });
        next(req, res).await
    };

    // Route A: uses (auth_mw, audit_mw) tuple
    router.get_with(
        "/profile",
        (auth_mw, audit_mw),
        |req: Request<()>, res: Response| async move {
            let user = req.must_get::<AuthUser>();
            let audit = req.must_get_custom_data::<AuditLog>();

            assert_eq!(user.id, 101);
            assert_eq!(audit.action, "audited:alice");

            res.send("success")
        },
    );

    // Route B: public route without auth middleware
    router.get("/public", |req: Request<()>, res: Response| async move {
        // Must be None on Route B! No data pollution from Route A!
        assert_eq!(req.get::<AuthUser>(), None);
        assert_eq!(req.get_custom_data::<AuditLog>(), None);

        res.send("public")
    });

    // 1. Execute Request A (hitting /profile)
    let (handler_a, _) = router
        .find_route(&hyper::Method::GET, "/profile")
        .expect("Route /profile must be found");
    let req_a = Request::mock_stateless(hyper::Method::GET, "/profile");
    let res_a = handler_a(req_a, Response::new()).await;
    assert_eq!(res_a.get_status(), hyper::StatusCode::OK);

    // 2. Execute Request B (hitting /public)
    let (handler_b, _) = router
        .find_route(&hyper::Method::GET, "/public")
        .expect("Route /public must be found");
    let req_b = Request::mock_stateless(hyper::Method::GET, "/public");
    let res_b = handler_b(req_b, Response::new()).await;
    assert_eq!(res_b.get_status(), hyper::StatusCode::OK);
}

#[tokio::test]
async fn test_typed_query_deserialization_through_router() {
    #[derive(serde::Deserialize, serde::Serialize, Debug, Clone, PartialEq)]
    struct AdmobSsvQuery {
        ad_network: Option<String>,
        reward_amount: Option<u64>,
        user_id: Option<String>,
        signature: Option<String>,
    }

    let mut router = Router::<()>::new();
    router.get("/ssv", |req: Request<()>, res: Response| async move {
        match req.query::<AdmobSsvQuery>() {
            Ok(params) => {
                assert_eq!(req.query_param("user_id"), Some("u_42"));
                assert_eq!(
                    req.query_map().get("ad_network").map(String::as_str),
                    Some("admob")
                );
                res.status(200).json(params)
            }
            Err(e) => res.status(e.status_code()).send(e.to_string()),
        }
    });

    let (handler, _) = router
        .find_route(&hyper::Method::GET, "/ssv")
        .expect("Route /ssv must be found");

    let req = Request::mock_stateless(
        hyper::Method::GET,
        "/ssv?ad_network=admob&reward_amount=100&user_id=u_42",
    );
    let res = handler(req, Response::new()).await;
    assert_eq!(res.get_status(), hyper::StatusCode::OK);

    let bad_req = Request::mock_stateless(hyper::Method::GET, "/ssv?reward_amount=invalid");
    let bad_res = handler(bad_req, Response::new()).await;
    assert_eq!(bad_res.get_status(), hyper::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_question_mark_error_propagation_with_into_response() {
    #[derive(serde::Deserialize, serde::Serialize, Debug)]
    struct SearchQuery {
        page: Option<u32>,
        tags: Option<Vec<String>>,
    }

    let mut router = Router::<()>::new();

    // Handler uses `?` directly and wraps the success path in `Ok(...)`
    router.get("/search", |req: Request<()>, res: Response| async move {
        let params: SearchQuery = req.query()?;
        Ok(res.status(200).json(params))
    });

    // Middleware using `?` in a tuple chain alongside a Response-returning middleware
    let guard_mw = |req: Request<()>, res: Response, next: Next<()>| async move {
        let _params: SearchQuery = req.query()?;
        Ok(next(req, res).await)
    };
    let tag_mw = |mut req: Request<()>, res: Response, next: Next<()>| async move {
        req.set("tagged".to_string());
        next(req, res).await
    };
    router.get_with(
        "/guarded-search",
        (guard_mw, tag_mw),
        |req: Request<()>, res: Response| async move {
            let params: SearchQuery = req.query()?;
            let tag = req.must_get::<String>();
            Ok(res.status(200).json(serde_json::json!({
                "tag": tag,
                "page": params.page,
            })))
        },
    );

    let (handler, _) = router
        .find_route(&hyper::Method::GET, "/search")
        .expect("Route /search must be found");

    let ok_req = Request::mock_stateless(hyper::Method::GET, "/search?page=2&tags[]=a&tags[]=b");
    let ok_res = handler(ok_req, Response::new()).await;
    assert_eq!(ok_res.get_status(), hyper::StatusCode::OK);

    // Invalid query triggers `?` early return -> Error::ParseError -> HTTP 400
    let err_req = Request::mock_stateless(hyper::Method::GET, "/search?page=not_a_number");
    let err_res = handler(err_req, Response::new()).await;
    assert_eq!(err_res.get_status(), hyper::StatusCode::BAD_REQUEST);

    let (guarded_handler, _) = router
        .find_route(&hyper::Method::GET, "/guarded-search")
        .expect("Route /guarded-search must be found");
    let guarded_ok = Request::mock_stateless(hyper::Method::GET, "/guarded-search?page=5");
    let guarded_res = guarded_handler(guarded_ok, Response::new()).await;
    assert_eq!(guarded_res.get_status(), hyper::StatusCode::OK);

    let guarded_err = Request::mock_stateless(hyper::Method::GET, "/guarded-search?page=bad");
    let guarded_err_res = guarded_handler(guarded_err, Response::new()).await;
    assert_eq!(guarded_err_res.get_status(), hyper::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_or_nitrox_error_and_safe_default_responses() {
    use nitrox::prelude::NitroxResultExt;

    let mut router = Router::<()>::new();

    let auth_mw = |req: Request<()>, res: Response, next: Next<()>| async move {
        let token = req
            .bearer_token()
            .or_nitrox_error_message(401, "Missing Bearer token")?;
        if token != "secret" {
            return Ok(res.status(403).json(serde_json::json!({ "error": "Forbidden token" })));
        }
        Ok(next(req, res).await)
    };

    router.get_with("/items/:id", auth_mw, |req: Request<()>, res: Response| async move {
        let id: u64 = req
            .param("id")
            .or_nitrox_error(400)?
            .parse()
            .or_nitrox_error_message(400, "Item id must be a positive integer")?;

        if id == 99 {
            // Simulate internal DB error that must never leak to clients by default
            let db_res: std::result::Result<(), &str> =
                Err("postgres://admin:pass@10.0.0.9/prod failed");
            db_res.or_nitrox_error(500)?;
        }

        let item = if id == 1 { Some("Widget") } else { None };
        let name = item.or_nitrox_error_message(404, "Item not found")?;

        Ok(res.status(200).json(serde_json::json!({ "id": id, "name": name })))
    });

    let (handler, params) = router
        .find_route(&hyper::Method::GET, "/items/1")
        .expect("Route must match");

    // 1. Missing token -> middleware uses or_nitrox_error_message(401, ...)
    let mut no_auth = Request::mock_stateless(hyper::Method::GET, "/items/1");
    no_auth.set_params(params.clone());
    let no_auth_res = handler(no_auth, Response::new()).await;
    assert_eq!(no_auth_res.get_status().as_u16(), 401);
    assert_eq!(
        std::str::from_utf8(no_auth_res.get_body()).unwrap(),
        r#"{"error":"Missing Bearer token"}"#
    );

    // 2. Internal 500 error -> sanitized automatically (no DB URL in response!)
    let (h_99, p_99) = router.find_route(&hyper::Method::GET, "/items/99").unwrap();
    let mut req_99 = Request::mock_stateless(hyper::Method::GET, "/items/99");
    req_99.set_params(p_99);
    // Test via direct handler with Authorization header
    let app = Nitrox::new();
    app.get("/db-boom", |_req, _res| async move {
        let db_res: std::result::Result<(), &str> = Err("secret-db-host-10.0.0.9");
        db_res.or_nitrox_error(500)?;
        Ok(Response::new())
    });
    let state = app.build_server_state();
    let (h_boom, _) = state.router.find_route(&hyper::Method::GET, "/db-boom").unwrap();
    let boom_res = h_boom(Request::mock_stateless(hyper::Method::GET, "/db-boom"), Response::new()).await;
    assert_eq!(boom_res.get_status().as_u16(), 500);
    assert_eq!(
        std::str::from_utf8(boom_res.get_body()).unwrap(),
        r#"{"error":"Internal Server Error"}"#
    );
    let _ = (h_99, req_99);
}

#[tokio::test]
async fn test_live_websocket_upgrade_rooms_auth_and_disconnect() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    #[derive(Clone)]
    struct WsAuthUser {
        name: String,
    }

    struct WsTestState {
        ws: WsServer,
    }

    let app = Nitrox::with_state(WsTestState {
        ws: WsServer::new(),
    });

    // Room chat route with automatic WsServer attach + cleanup on disconnect
    app.ws("/ws/chat/:room", |mut socket| async move {
        let room = socket
            .param("room")
            .cloned()
            .unwrap_or_else(|| "lobby".to_string());
        socket.attach(&socket.state.ws);
        socket.state.ws.join_room(&room, socket.id().to_string());

        let _ = socket
            .send_json(&serde_json::json!({ "joined": room, "id": socket.id() }))
            .await;

        while let Some(msg) = socket.recv().await {
            match msg {
                WsMessage::Text(text) => {
                    socket
                        .state
                        .ws
                        .broadcast_to_room(&room, WsMessage::Text(text))
                        .await;
                }
                WsMessage::Close => break,
                _ => {}
            }
        }
    });

    // Authenticated WebSocket route: validates ?token=... BEFORE upgrading
    let ws_auth = |mut req: Request<WsTestState>, res: Response, next: Next<WsTestState>| async move {
        if req.query_param("token") != Some("valid-secret") {
            return res.status(401).json(serde_json::json!({ "error": "Unauthorized" }));
        }
        req.set(WsAuthUser {
            name: "alice".to_string(),
        });
        next(req, res).await
    };

    app.ws_with("/ws/private", ws_auth, |mut socket| async move {
        let user = socket.must_get::<WsAuthUser>().clone();
        let _ = socket.send_text(format!("hello:{}", user.name)).await;
        while let Some(msg) = socket.recv().await {
            if let WsMessage::Text(text) = msg {
                let _ = socket.send_text(format!("{}:{}", user.name, text)).await;
            }
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let ws_hub = app.state().ws.clone();

    let server_task = tokio::spawn(async move {
        let _ = app.serve_listener(listener).await;
    });

    // 1. Connect two real WebSocket clients to /ws/chat/lobby
    let url = format!("ws://127.0.0.1:{}/ws/chat/lobby", port);
    let (mut client1, resp1) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("client1 connect");
    assert_eq!(resp1.status().as_u16(), 101);

    let (mut client2, resp2) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("client2 connect");
    assert_eq!(resp2.status().as_u16(), 101);

    // Read welcome JSON messages
    let welcome1 = client1.next().await.unwrap().unwrap();
    assert!(welcome1.to_text().unwrap().contains("\"joined\":\"lobby\""));
    let welcome2 = client2.next().await.unwrap().unwrap();
    assert!(welcome2.to_text().unwrap().contains("\"joined\":\"lobby\""));

    assert_eq!(ws_hub.connection_count(), 2);
    assert_eq!(ws_hub.room("lobby").count(), 2);

    // 2. Client 1 sends message -> broadcast_to_room delivers to both Client 1 and Client 2
    client1
        .send(Message::Text("hello room".into()))
        .await
        .unwrap();

    let recv1 = client1.next().await.unwrap().unwrap();
    let recv2 = client2.next().await.unwrap().unwrap();
    assert_eq!(recv1.to_text().unwrap(), "hello room");
    assert_eq!(recv2.to_text().unwrap(), "hello room");

    // 3. Unauthenticated /ws/private handshake must be rejected with HTTP 401 before upgrade
    let unauth_url = format!("ws://127.0.0.1:{}/ws/private?token=wrong", port);
    let err = tokio_tungstenite::connect_async(&unauth_url)
        .await
        .expect_err("unauthenticated WS handshake must be rejected");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status().as_u16(), 401);
        }
        other => panic!("Expected HTTP 401 rejection, got: {:?}", other),
    }

    // 4. Authenticated /ws/private handshake succeeds and receives middleware data via must_get
    let auth_url = format!("ws://127.0.0.1:{}/ws/private?token=valid-secret", port);
    let (mut auth_client, auth_resp) = tokio_tungstenite::connect_async(&auth_url)
        .await
        .expect("authenticated WS handshake must succeed");
    assert_eq!(auth_resp.status().as_u16(), 101);
    let greeting = auth_client.next().await.unwrap().unwrap();
    assert_eq!(greeting.to_text().unwrap(), "hello:alice");

    // 5. Closing client1 automatically unregisters from WsServer & leaves "lobby" via Drop
    let _ = client1.close(None).await;
    drop(client1);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(ws_hub.connection_count(), 1);
    assert_eq!(ws_hub.room("lobby").count(), 1);

    let _ = client2.close(None).await;
    let _ = auth_client.close(None).await;
    server_task.abort();
}
