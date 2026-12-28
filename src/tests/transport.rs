use super::*;

#[tokio::test]
async fn aborted_server_releases_connections_before_log_collection() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config {
        port: addr.port(),
        ..Config::default()
    };
    config.log.level = crate::log::Level::Off;
    let (log, writer) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let local = socket::Local {
        listener,
        limit: Duration::from_secs(10),
        abort_io: CancellationToken::new(),
    };
    let http = tokio::spawn(serve(local, app.clone()));
    // ヘッダー途中の接続を残し、後続の要求が処理されたことを確認してから親を止める。
    let mut stalled = TcpStream::connect(addr).await.unwrap();
    stalled
        .write_all(b"POST /api/v1/clock HTTP/1.1\r\nHost: ")
        .await
        .unwrap();
    let mut probe = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST /api/v1/clock HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    probe.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(2), probe.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    http.abort();
    assert!(http.await.unwrap_err().is_cancelled());

    let input = input_worker.begin_shutdown();
    app.closing.cancel();
    input.await.unwrap();
    app.media.shutdown_all().await.unwrap();
    drop(app);
    tokio::time::timeout(Duration::from_secs(2), log::finish(writer))
        .await
        .expect("stalled connection retained log sender")
        .unwrap();
    drop(stalled);
}

#[tokio::test]
async fn dropping_mcp_response_releases_handler_without_cancelling_input() {
    let (mut s, router, input_worker) = fixture();
    connect(&s).await;
    let request = tokio::spawn(async move {
        let args = json!({
            "start_us":0,
            "commands":[{"patch":{"press":["A"]},"hold_us":i64::MAX}],
            "capture_offsets_us":[0,i64::MAX-1]
        });
        tool(&router, "act_and_observe", args).await
    });
    let status = || async { json!(s.input.status().await.unwrap()) };
    tokio::time::timeout(Duration::from_secs(2), async {
        while status().await["state"]["buttons"] != json!(["A"]) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("mock press");

    // 応答を待つ側だけを破棄。遠い解除予定まで rmcp のタスクが App を保持しないこと。
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        while Arc::get_mut(&mut s).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("MCP handler still owns the application");
    let state = json!(s.input.status().await.unwrap());
    assert_eq!(state["state"]["buttons"], json!(["A"]));
    assert_eq!(state["pending_commands"], 1);
    assert_eq!(s.input.stop().await.unwrap().cancelled, 1);
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn http_drain_preserves_io_errors_and_panics() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let abort_io = CancellationToken::new();
    let failed = tokio::spawn(async { Err(std::io::Error::other("injected failure")) });
    let panicked = tokio::spawn(async { panic!("server task failed") });
    for task in [failed, panicked] {
        assert!(drain_http(task, &abort_io, deadline).await.is_err());
        assert!(!abort_io.is_cancelled());
    }
}

#[tokio::test]
async fn http_drain_interrupts_io_but_waits_for_the_servers_result() {
    let abort_io = CancellationToken::new();
    let interrupted = abort_io.clone();
    let http = tokio::spawn(async move {
        interrupted.cancelled().await;
        Err(std::io::Error::other("failed during shutdown"))
    });
    let drain = drain_http(http, &abort_io, Instant::now());
    let error = tokio::time::timeout(Duration::from_secs(2), drain)
        .await
        .unwrap()
        .unwrap_err();
    assert!(abort_io.is_cancelled());
    assert!(error.contains("failed during shutdown"));
}

#[tokio::test]
async fn rejects_wrong_host_or_origin_before_input() {
    let (_, r, input_worker) = fixture();
    for (host, origin) in [
        ("other:8000", "http://localhost:8000"),
        ("localhost:8000", "http://localhost:9000"),
    ] {
        let response = r
            .clone()
            .oneshot(
                Request::post("/api/v1/input/connect")
                    .header("host", host)
                    .header("origin", origin)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"device":"mock"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        let problem = to_bytes(response.into_body(), 4096).await.unwrap();
        let p: Value = serde_json::from_slice(&problem).unwrap();
        assert_eq!(p["status"], 403);
        assert_eq!(p["code"], "forbidden");
    }
    let v = request(&r, "POST", "/api/v1/input/status", "{}", 200).await;
    assert_eq!(v["target"], Value::Null);
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn documented_http_methods_reach_handlers_without_devices() {
    let (_, r, input_worker) = fixture();
    let spec: Value = serde_json::from_str(include_str!("../../docs/openapi.json")).unwrap();
    for (path, methods) in spec["paths"].as_object().unwrap() {
        let path = format!("/api/v1{path}");
        let method = if methods.get("post").is_some() {
            "POST"
        } else {
            "GET"
        };
        let opposite = if method == "POST" { "GET" } else { "POST" };
        request(&r, opposite, &path, "", 405).await;
        // 不正な本文なら機器列挙や接続を起こさずに POST の受付を確認できる。
        if method == "POST" {
            request(&r, method, &path, "[]", 400).await;
        } else {
            request(&r, method, &path, "", 409).await;
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}
#[tokio::test]
async fn shutdown_interrupts_unfinished_body() {
    assert_body_interrupted("/api/v1/clock", 503).await;
    assert_body_interrupted("/mcp", 500).await;
}
async fn assert_body_interrupted(path: &'static str, status: u16) {
    let (s, r, input_worker) = fixture();
    let (started, active) = tokio::sync::oneshot::channel();
    let body = Body::from_stream(async_stream::stream! {
        started.send(()).unwrap();
        std::future::pending::<()>().await;
        yield Ok::<_,std::io::Error>(bytes::Bytes::new());
    });
    let task = tokio::spawn(async move { request(&r, "POST", path, body, status).await });
    active.await.unwrap();
    s.closing.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn problem_identifies_the_class_and_the_bad_argument() {
    let (_, r, worker) = fixture();
    let problem = request(
        &r,
        "POST",
        "/api/v1/video/observe",
        r#"{"max_width":0}"#,
        400,
    )
    .await;
    assert_eq!(problem["status"], 400);
    assert_eq!(problem["type"], "urn:iota:invalid_argument");
    assert_eq!(problem["code"], "invalid_argument");
    assert_eq!(problem["pointer"], "/max_width");
    assert_ne!(problem["title"], problem["code"]);
    assert_ne!(problem["title"], problem["detail"]);
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn routing_and_rejections() {
    let (_, r, input_worker) = fixture();
    for (path, body) in [
        ("clock", "null"),
        ("clock", "[]"),
        ("clock", "{"),
        ("clock", "{\"extra\":1}"),
        ("clock?foo", "{}"),
        ("input/poll", r#"{"request_id":1,"wait_us":null}"#),
        ("input/act", r#"{"capture_offsets_us":[],"commands":[]}"#),
        ("video/observe", r#"{"max_width":0}"#),
        ("video/observe", r#"{"unknown":true}"#),
        ("video/observe", r#"{"format":"png","max_height":null}"#),
    ] {
        assert_eq!(
            request(&r, "POST", &format!("/api/v1/{path}"), body, 400).await["code"],
            "invalid_argument"
        );
    }
    assert_eq!(
        request(&r, "POST", "/api/v1/missing", "{}", 404).await["code"],
        "route_not_found"
    );
    for kind in ["video", "audio"] {
        let err = request(
            &r,
            "GET",
            &format!("/api/v1/{kind}/stream?generation="),
            "",
            400,
        )
        .await;
        assert_eq!(err["code"], "invalid_argument");
        assert_eq!(err["pointer"], "/generation");
    }
    for operation in ["poll", "cancel"] {
        let empty = json!({"request_id":""});
        let err = request(
            &r,
            "POST",
            &format!("/api/v1/input/{operation}"),
            empty.to_string(),
            400,
        )
        .await;
        assert_eq!(err["code"], "invalid_argument");
        assert_eq!(err["pointer"], "/request_id");
        let mcp = tool(&r, operation, empty).await;
        assert_eq!(mcp["isError"], true);
        assert_eq!(
            serde_json::from_str::<Value>(mcp["content"][0]["text"].as_str().unwrap()).unwrap(),
            err
        );
        request(
            &r,
            "POST",
            &format!("/api/v1/input/{operation}"),
            r#"{"id":"legacy"}"#,
            400,
        )
        .await;
        let payload = json!({"request_id":"unknown"});
        let http = request(
            &r,
            "POST",
            &format!("/api/v1/input/{operation}"),
            payload.to_string(),
            404,
        )
        .await;
        assert_eq!(http["code"], "request_not_found");
        let mcp = tool(&r, operation, payload).await;
        assert_eq!(mcp["isError"], true);
        assert_eq!(
            serde_json::from_str::<Value>(mcp["content"][0]["text"].as_str().unwrap()).unwrap(),
            http
        );
    }
    request(&r, "POST", "/api/v1/clock", " ".repeat((4 << 20) + 1), 413).await;
    request(&r, "HEAD", "/api/v1/video/stream", "", 405).await;
    request(&r, "GET", "/mcp", "", 405).await;
    request(
        &r,
        "GET",
        "/api/v1/audio/stream?generation=1&generation=2",
        "",
        400,
    )
    .await;
    request(&r, "GET", "/api/v1/missing", "", 404).await;
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn separate_body_limits_accept_exactly_four_mib() {
    let (_, r, input_worker) = fixture();
    for (path, json) in [
        ("/api/v1/clock", "{}"),
        ("/mcp", r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
    ] {
        let mut body = json.as_bytes().to_vec();
        body.resize(4 << 20, b' ');
        request(&r, "POST", path, body, 200).await;
    }
    request(&r, "POST", "/api/v1/audio/observe", "{}", 404).await;
    request(&r, "POST", "/mcp/other", "{}", 404).await;
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn common_layers_cover_rejections_and_log_once_per_request() {
    use std::fs;
    let c = Config::default();
    let mut settings = c.log.clone();
    let root = std::env::temp_dir().join(format!("iota-access-{}-{}", std::process::id(), now()));
    fs::create_dir(&root).unwrap();
    settings.path = root.clone();
    settings.level = crate::log::Level::Off;
    settings.access = true;
    let (log, worker) = Log::start(settings);
    let (s, input_worker) = server(c, log);
    let r = api::router(s.clone());
    let mut expected = vec![];
    for (path, method, origin, status) in [
        ("/api/v1/input/status", "POST", None, 200),
        ("/api/v1/clock?extra=1", "POST", None, 400),
        ("/api/v1/clock", "GET", None, 405),
        ("/missing", "POST", None, 404),
        ("/missing", "POST", Some("null"), 403),
        ("/api/v1/status", "POST", Some("http://elsewhere:8000"), 403),
        ("/mcp", "POST", Some("http://localhost:8000"), 200),
        ("/mcp", "POST", Some("http://localhost:8001"), 403),
        ("/mcp", "GET", None, 405),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8000")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(value) = origin {
            req = req.header("origin", value);
        }
        let body = if path == "/mcp" {
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#
        } else {
            "{}"
        };
        let res = r
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), status, "{path}");
        assert_eq!(res.headers()["cache-control"], "no-store");
        expected.push((path.split('?').next().unwrap(), status));
    }
    s.closing.cancel();
    for path in ["/api/v1/status", "/mcp"] {
        let err = request(&r, "POST", path, "{}", 503).await;
        if path != "/mcp" {
            assert_eq!(err["code"], "shutting_down");
        }
        expected.push((path, 503));
    }
    input_worker.begin_shutdown().await.unwrap();
    drop((r, s));
    crate::log::finish(worker).await.unwrap();
    let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let lines = fs::read_to_string(dir.join("access.jsonl")).unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(lines.lines().count(), expected.len());
    for (line, (path, status)) in lines.lines().zip(expected) {
        let record: Value = serde_json::from_str(line).unwrap();
        let access = &record["data"]["value"];
        assert_eq!(access["path"], path);
        assert_eq!(access["status"], status);
        assert!(access["requested_us"].is_u64() && access["elapsed_us"].is_u64());
    }
}

#[tokio::test]
async fn both_protocols_reject_missing_or_duplicate_host_and_duplicate_origin() {
    let (_, r, input_worker) = fixture();
    for path in ["/mcp", "/api/v1/clock"] {
        for (hosts, origins) in [(0, 0), (2, 0), (1, 2)] {
            let mut req = Request::post(path);
            for _ in 0..hosts {
                req = req.header("host", "localhost:8000");
            }
            for _ in 0..origins {
                req = req.header("origin", "http://localhost:8000");
            }
            let res = r
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), 403);
            assert_eq!(res.headers()["cache-control"], "no-store");
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn http_body_read_error_is_not_a_size_error() {
    let (_, r, input_worker) = fixture();
    // 受信した部分だけで正しい JSON になっていても、途中の通信エラーなら実行しない。
    let body = Body::from_stream(futures_util::stream::iter([
        Ok(bytes::Bytes::from_static(br#"{"device":"mock"}"#)),
        Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
    ]));
    let error = request(&r, "POST", "/api/v1/input/connect", body, 400).await;
    assert_eq!(error["code"], "invalid_argument");
    let state = request(&r, "POST", "/api/v1/input/status", "{}", 200).await;
    assert_eq!(state["status"], "disconnected");
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn http_accepts_only_application_json() {
    let (_, r, input_worker) = fixture();
    for (mime, status) in [
        ("application/json; charset=utf-8", 200),
        ("Application/JSON", 200),
        ("application/problem+json", 415),
        ("text/json", 415),
        ("text/plain", 415),
    ] {
        let req = Request::post("/api/v1/clock")
            .header("host", "localhost:8000")
            .header("content-type", mime)
            .body(Body::from("{}"))
            .unwrap();
        let res = r.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), status, "{mime}");
        if status == 415 {
            let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["code"],
                "unsupported_media_type"
            );
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn default_http_port_allows_omitted_port_in_host_and_origin() {
    let mut config = Config {
        port: 80,
        ..Config::default()
    };
    config.log.level = crate::log::Level::Off;
    let (log, _) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let router = api::router(app.clone());
    for path in ["/api/v1/clock", "/mcp"] {
        for (host, origin, status) in [
            ("localhost", "http://127.0.0.1", 200),
            ("127.0.0.1:80", "http://localhost:80", 200),
            ("localhost:81", "http://localhost", 403),
            ("localhost", "https://localhost", 403),
        ] {
            let body = if path == "/mcp" {
                r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#
            } else {
                "{}"
            };
            let request = Request::post(path)
                .header("host", host)
                .header("origin", origin)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(body))
                .unwrap();
            let res = router.clone().oneshot(request).await.unwrap();
            assert_eq!(res.status(), status, "{path} {host} {origin}");
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}
