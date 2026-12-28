mod transport;

use super::*;
use axum::Router;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(crate) fn fixture() -> (App, Router, input::InputWorker) {
    fixture_with_capacity(Config::default().max_pending)
}
fn fixture_with_capacity(max_pending: usize) -> (App, Router, input::InputWorker) {
    let mut c = Config {
        input: Some(crate::input::Target::Mock),
        video: Some("mock".into()),
        max_pending,
        mock_width: 32,
        mock_height: 24,
        ..Config::default()
    };
    c.log.level = crate::log::Level::Off;
    let (log, _) = Log::start(c.log.clone());
    let (s, input_worker) = server(c, log);
    let router = api::router(s.clone());
    (s, router, input_worker)
}
pub(crate) async fn response(
    router: &Router,
    method: &str,
    path: &str,
    body: impl Into<Body>,
    status: u16,
) -> axum::response::Response {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("host", "localhost:8000")
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(body.into())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), status, "{path}");
    assert_eq!(response.headers()["cache-control"], "no-store");
    if status >= 400 && path != "/mcp" {
        assert_eq!(
            response.headers()["content-type"],
            "application/problem+json"
        );
    }
    response
}

pub(crate) async fn request(
    router: &Router,
    method: &str,
    path: &str,
    body: impl Into<Body>,
    status: u16,
) -> Value {
    let response = response(router, method, path, body, status).await;
    if path == "/mcp" && status >= 400 {
        return Value::Null;
    }
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}
#[tokio::test]
async fn shared_input_and_mcp_protocol() {
    let (_, r, input_worker) = fixture();
    request(
        &r,
        "POST",
        "/api/v1/input/connect",
        r#"{"device":"mock"}"#,
        200,
    )
    .await;
    let reply = request(
        &r,
        "POST",
        "/api/v1/input/dispatch",
        r#"{"commands":[{"replace":{}}]}"#,
        200,
    )
    .await;
    let rpc = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"poll","arguments":{"request_id":reply["request_id"],"wait_us":1000000}}});
    let result = request(&r, "POST", "/mcp", rpc.to_string(), 200).await;
    let report: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["input"]["status"], "completed");
    assert_eq!(report["captures"][0]["slot"], "latest");
    assert_eq!(report["captures"][0]["error"]["code"], "disconnected");
    assert_eq!(report, result["result"]["structuredContent"]);
    assert!(report["input"].get("sent_us").is_none());
    assert_eq!(
        result["result"]["_meta"]["sent_us"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(result["result"]["isError"], false);
    request(
        &r,
        "POST",
        "/mcp",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        202,
    )
    .await;
    request(&r, "POST", "/api/v1/input/disconnect", "{}", 200).await;
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn image_options_and_catalog() {
    let (_, r, input_worker) = fixture();
    request(
        &r,
        "POST",
        "/api/v1/video/observe",
        r#"{"format":"raw","max_width":1,"after_us":1}"#,
        409,
    )
    .await;
    request(
        &r,
        "POST",
        "/api/v1/video/observe",
        r#"{"format":"raw","other":1}"#,
        400,
    )
    .await;
    let v = request(
        &r,
        "POST",
        "/mcp",
        r#"{"jsonrpc":"2.0","method":"tools/list","id":3}"#,
        200,
    )
    .await;
    let tools = v["result"]["tools"].as_array().unwrap();
    let bad_cursor =
        json!({"jsonrpc":"2.0","id":5,"method":"tools/list","params":{"cursor":"invalid"}});
    let reply = request(&r, "POST", "/mcp", bad_cursor.to_string(), 200).await;
    assert_eq!(reply["error"]["code"], -32602);
    let mut names = std::collections::HashSet::new();
    for tool in tools {
        assert!(names.insert(tool["name"].as_str().unwrap()));
        let name = tool["name"].as_str().unwrap();
        if matches!(name, "observe" | "act_and_observe") {
            assert!(tool.get("outputSchema").is_none(), "{name}");
        } else {
            assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        }
        let read_only = matches!(
            name,
            "observe" | "poll" | "status" | "clock" | "list_devices"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        assert_eq!(tool["annotations"]["destructiveHint"], !read_only, "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        let call = json!({"jsonrpc":"2.0","method":"tools/call","id":4,"params":{"name":tool["name"],"arguments":{"unknown":true}}});
        let reply = request(&r, "POST", "/mcp", call.to_string(), 200).await;
        assert_eq!(reply["result"]["isError"], true, "{}", tool["name"]);
    }
    assert_eq!(names.len(), 12);
    assert!(
        names.contains("connect_device")
            && names.contains("list_devices")
            && names.contains("disconnect_device")
    );
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_capture_keeps_timing_out_of_content() {
    let (_, r, input_worker) = fixture();
    for kind in ["input", "video"] {
        request(
            &r,
            "POST",
            &format!("/api/v1/{kind}/connect"),
            r#"{"device":"mock"}"#,
            200,
        )
        .await;
    }
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"act_and_observe","arguments":{"commands":[{"replace":{}}],"max_width":16}}});
    let result = request(&r, "POST", "/mcp", call.to_string(), 200).await;
    assert!(result["result"].get("structuredContent").is_none());
    let content = result["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["mimeType"], "image/png");
    assert!(content[0]["data"].as_str().unwrap().starts_with("iVBOR"));
    let meta = &result["result"]["_meta"];
    assert_eq!(meta["sent_us"].as_array().unwrap().len(), 1);
    let image = &meta["captures"][0]["image"];
    assert_eq!(image["request_id"], meta["request_id"]);
    assert_eq!(image["width"], 16);
    assert_eq!(image["height"], 12);
    request(&r, "POST", "/api/v1/video/disconnect", "{}", 200).await;
    input_worker.begin_shutdown().await.unwrap();
}
#[tokio::test]
async fn discover_and_use_input_without_guessing_device_or_ids() {
    let (s, r, input_worker) = fixture();
    let state = request(&r, "POST", "/api/v1/status", "{}", 200).await;
    assert_eq!(state["input"]["status"], "disconnected");
    let repeated = request(&r, "POST", "/api/v1/input/disconnect", "{}", 200).await;
    assert_eq!(repeated, state["input"]);
    assert_eq!(state["limits"]["max_wait_us"], s.c.wait_us);
    assert_eq!(state["mcp"]["default_max_width"], s.c.max_width);
    assert_eq!(state["mcp"]["default_max_height"], s.c.max_height);
    assert!(state["limits"].get("max_width").is_none());
    request(
        &r,
        "POST",
        "/api/v1/input/connect",
        r#"{"device":"ch552:COM0"}"#,
        400,
    )
    .await;
    let device = request(
        &r,
        "POST",
        "/api/v1/input/connect",
        r#"{"device":"mock"}"#,
        200,
    )
    .await;
    assert_eq!(device["capabilities"]["touch"]["width"], 320);
    let bad = request(
        &r,
        "POST",
        "/api/v1/input/act",
        r#"{"commands":[{"patch":{"left":[0,101]}}]}"#,
        400,
    )
    .await;
    assert_eq!(bad["pointer"], "/commands/0/patch/left/1");
    let receipt = request(
        &r,
        "POST",
        "/api/v1/input/dispatch",
        r#"{"commands":[{"offset_us":60000000,"replace":{}}]}"#,
        200,
    )
    .await;
    let key = receipt["request_id"].as_str().unwrap();
    let old = key.replace(state["instance_id"].as_str().unwrap(), "old-instance");
    request(
        &r,
        "POST",
        "/api/v1/input/cancel",
        json!({"request_id":old}).to_string(),
        404,
    )
    .await;
    let report = request(
        &r,
        "POST",
        "/api/v1/input/cancel",
        json!({"request_id":key}).to_string(),
        200,
    )
    .await;
    assert_eq!(report["reason"]["code"], "cancel");
    input_worker.begin_shutdown().await.unwrap();
}

pub(crate) async fn tool(r: &Router, name: &str, a: Value) -> Value {
    let body =
        json!({"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":name,"arguments":a}});
    request(r, "POST", "/mcp", body.to_string(), 200).await["result"].clone()
}

async fn check_input_rejection(r: &Router, mut args: Value, code: Code, pointer: Option<&str>) {
    let http = request(
        r,
        "POST",
        "/api/v1/input/connect",
        args.to_string(),
        code.status().as_u16(),
    )
    .await;
    args["kind"] = json!("input");
    let result = tool(r, "connect_device", args).await;
    assert_eq!(result["isError"], true);
    let mcp: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    for error in [http, mcp] {
        assert_eq!(error["code"], code.to_string());
        assert_eq!(error["pointer"].as_str(), pointer);
    }
}

#[tokio::test]
async fn mock_input_requires_explicit_configuration() {
    let mut c = Config::default();
    c.log.level = crate::log::Level::Off;
    let (log, _) = Log::start(c.log.clone());
    let (s, input_worker) = server(c, log);
    let r = api::router(s.clone());
    check_input_rejection(&r, json!({"device":"mock"}), Code::MockDisabled, None).await;
    assert_eq!(
        json!(s.input.status().await.unwrap())["status"],
        "disconnected"
    );
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn enabling_mock_video_does_not_enable_mock_audio() {
    let (s, r, input_worker) = fixture();
    let args = r#"{"device":"mock"}"#;
    let video = request(&r, "POST", "/api/v1/video/connect", args, 200).await;
    assert_eq!(video["status"], "connected");
    let http = request(&r, "POST", "/api/v1/audio/connect", args, 403).await;
    let reply = tool(
        &r,
        "connect_device",
        json!({"kind":"audio","device":"mock"}),
    )
    .await;
    assert_eq!(reply["isError"], true);
    let mcp: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(http["code"], "mock_disabled");
    assert_eq!(mcp, http);
    let status = request(&r, "POST", "/api/v1/status", "{}", 200).await;
    assert_eq!(status["video"]["format"], video["format"]);
    assert_eq!(status["audio"]["status"], "disconnected");
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn rejected_input_connections_preserve_the_active_device() {
    let (s, r, input_worker) = fixture();
    s.input.connect(input::Target::Mock).await.unwrap();
    request(
        &r,
        "POST",
        "/api/v1/input/act",
        r#"{"commands":[{"patch":{"press":["A"]}}]}"#,
        200,
    )
    .await;
    let before = json!(s.input.status().await.unwrap());
    assert_eq!(before["state"]["buttons"], json!(["A"]));
    for (args, pointer) in [
        (
            json!({"protocol":"3ds","port":"COM3","baud_rate":38400}),
            "/baud_rate",
        ),
        (
            json!({"protocol":"3ds","port":"COM3","baud_rate":null}),
            "/baud_rate",
        ),
        (json!({"protocol":"3ds","port":"COM3:9600"}), "/port"),
        (json!({"protocol":"mock","port":"COM3"}), "/protocol"),
    ] {
        check_input_rejection(&r, args, Code::InvalidArgument, Some(pointer)).await;
        assert_eq!(json!(s.input.status().await.unwrap()), before);
    }
    check_input_rejection(&r, json!({"device":"mock"}), Code::AlreadyConnected, None).await;
    assert_eq!(json!(s.input.status().await.unwrap()), before);
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_uses_confirmed_connection_and_reports_partial_success() {
    let (_, r, input_worker) = fixture();
    for version in ["2025-06-18", "2025-11-25"] {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":version,"clientInfo":{"name":"test","version":"1"},"capabilities":{}
        }});
        let reply = request(&r, "POST", "/mcp", init.to_string(), 200).await;
        assert_eq!(reply["result"]["serverInfo"]["name"], "iota");
        assert_eq!(reply["result"]["protocolVersion"], version);
    }
    let bad = tool(
        &r,
        "connect_device",
        json!({"kind":"input","device":"mock","protocol":"3ds"}),
    )
    .await;
    assert_eq!(bad["isError"], true);
    let state = tool(
        &r,
        "connect_device",
        json!({"kind":"input","device":"mock"}),
    )
    .await;
    assert_eq!(state["structuredContent"]["kind"], "input");
    assert_eq!(state["structuredContent"]["status"], "connected");
    let a = tool(
        &r,
        "act_and_observe",
        json!({"commands":[{"patch":{"press":["A"]}}]}),
    )
    .await;
    assert_eq!(a["isError"], false);
    assert_eq!(a["structuredContent"]["input"]["sent"], 1);
    assert!(a["structuredContent"]["input"].get("request_id").is_none());
    assert!(a["structuredContent"]["captures"][0]["error"].is_object());
    let current = tool(&r, "status", json!({})).await;
    assert_eq!(
        current["structuredContent"]["input"]["state"]["buttons"],
        json!(["A"])
    );
    tool(&r, "stop", json!({})).await;
    let off = tool(&r, "disconnect_device", json!({"kind":"input"})).await;
    assert_eq!(off["structuredContent"]["kind"], "input");
    assert_eq!(off["structuredContent"]["status"], "disconnected");
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_transport_rejects_invalid_requests_before_invoking_tools() {
    let (_, r, input_worker) = fixture();
    const ACCEPT: &str = "application/json, text/event-stream";
    for (origin, accept, expected) in [
        ("http://localhost:8000", "text/plain", 406),
        ("http://example.org", ACCEPT, 403),
        ("http://localhost:8000", ACCEPT, 200),
    ] {
        let res = r
            .clone()
            .oneshot(
                Request::post("/mcp")
                    .header("host", "localhost:8000")
                    .header("origin", origin)
                    .header("content-type", "application/json")
                    .header("accept", accept)
                    .body(Body::from(r#"{"jsonrpc":"2.0","method":"ping","id":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
    }
    request(&r, "POST", "/mcp", " ".repeat(api::MAX_BODY_BYTES + 1), 413).await;
    let unknown = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"unknown","arguments":{}}});
    let reply = request(&r, "POST", "/mcp", unknown.to_string(), 200).await;
    assert_eq!(reply["error"]["code"], -32602);
    input_worker.begin_shutdown().await.unwrap();
}

async fn mcp_request(r: &Router, version: &str, method: &str) -> Value {
    let mut req = Request::post("/mcp")
        .header("host", "localhost:8000")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("Mcp-Protocol-Version", version)
        .header("Mcp-Method", method);
    let mut params = json!({});
    if version == "2026-07-28" {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": {"name":"test","version":"1"},
            "io.modelcontextprotocol/clientCapabilities": {}
        });
    }
    if method == "tools/call" {
        req = req.header("Mcp-Name", "clock");
        params["name"] = json!("clock");
        params["arguments"] = json!({});
    }
    let body = json!({"jsonrpc":"2.0","id":"sample","method":method,"params":params});
    let res = r
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["id"], "sample");
    reply["result"].clone()
}

#[tokio::test]
async fn mcp_discovery_and_stateless_call() {
    let (_, r, input_worker) = fixture();
    let version = "2026-07-28";
    let discovery = mcp_request(&r, version, "server/discover").await;
    assert_eq!(
        discovery["supportedVersions"],
        json!(["2025-06-18", "2025-11-25", version])
    );
    let result = mcp_request(&r, version, "tools/call").await;
    assert_eq!(result["structuredContent"]["clock"], "QPC");
    input_worker.begin_shutdown().await.unwrap();
}

const MCP_TOOLS: &str = "docs/mcp-tools.json";

async fn mcp_tools(r: &Router, version: &str) -> Vec<Value> {
    let mut result = mcp_request(r, version, "tools/list").await;
    let Value::Array(mut tools) = result["tools"].take() else {
        panic!("tools/list: {result}")
    };
    tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    tools
}

#[tokio::test]
#[ignore = "配布用の MCP ツール定義を明示的に更新する"]
async fn export_contract_mcp() {
    let (_, r, input_worker) = fixture();
    let tools = mcp_tools(&r, "2025-11-25").await;
    input_worker.begin_shutdown().await.unwrap();
    std::fs::write(
        MCP_TOOLS,
        serde_json::to_string_pretty(&tools).unwrap() + "\n",
    )
    .unwrap();
}

#[tokio::test]
async fn all_mcp_versions_match_published_tools() {
    let (_, r, input_worker) = fixture();
    let baseline: Vec<Value> = serde_json::from_slice(&std::fs::read(MCP_TOOLS).unwrap()).unwrap();
    assert_eq!(baseline.len(), 12);
    assert_eq!(
        baseline
            .iter()
            .filter(|t| t.get("outputSchema").is_some())
            .count(),
        10
    );
    for version in ["2026-07-28", "2025-11-25", "2025-06-18"] {
        let tools = mcp_tools(&r, version).await;
        assert_eq!(tools.len(), baseline.len(), "{version}");
        for (tool, expected) in tools.iter().zip(&baseline) {
            assert!(
                tool == expected,
                "{version} {} の定義に差分があります。cargo test --locked export_contract -- --ignored",
                expected["name"]
            );
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_rejects_invalid_arguments_before_side_effects() {
    let (s, r, input_worker) = fixture();
    request(
        &r,
        "POST",
        "/api/v1/input/connect",
        r#"{"device":"mock"}"#,
        200,
    )
    .await;
    request(
        &r,
        "POST",
        "/api/v1/input/act",
        r#"{"commands":[{"patch":{"press":["A"]}}]}"#,
        200,
    )
    .await;
    let too_many = vec![0; s.c.max_captures];
    let reply = tool(
        &r,
        "act_and_observe",
        json!({"commands":[{"replace":{}}],"capture_offsets_us":too_many}),
    )
    .await;
    assert_eq!(reply["isError"], true);
    let error: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["code"], "capture_limit_exceeded");
    assert_eq!(error["pointer"], "/capture_offsets_us");
    for (name, arguments, pointer) in [
        (
            "dispatch",
            json!({"commands":[{"mode":{"replace":null}}]}),
            Some("/commands/0/mode"),
        ),
        ("dispatch", json!({"commands":[[]]}), Some("/commands/0")),
        (
            "disconnect_device",
            json!({"kind":{"input":null}}),
            Some("/kind"),
        ),
        ("stop", json!({"unknown":true}), None),
        ("observe", json!({"after_us":-1}), Some("/after_us")),
        (
            "poll",
            json!({"request_id":"missing","max_height":0}),
            Some("/max_height"),
        ),
        (
            "dispatch",
            json!({"commands":[{"replace":{}}],"capture_offsets_us":[]}),
            Some("/capture_offsets_us"),
        ),
        (
            "act_and_observe",
            json!({"commands":[{"replace":{}}],"max_height":null}),
            Some("/max_height"),
        ),
        (
            "act_and_observe",
            json!({"commands":[{"patch":{"press":[null]}}]}),
            Some("/commands/0/patch/press/0"),
        ),
        ("observe", json!({"max_width":null}), Some("/max_width")),
        (
            "poll",
            json!({"request_id":"invalid","wait_us":null}),
            Some("/wait_us"),
        ),
        (
            "dispatch",
            json!({"commands":[{"replace":{}},{"patch":{"left":[0,"bad"]}}]}),
            Some("/commands/1/patch/left/1"),
        ),
        (
            "act_and_observe",
            json!({"commands":[{"replace":{}}],"max_width":0}),
            Some("/max_width"),
        ),
        (
            "connect_device",
            json!({"kind":"input","device":"mock","port":null}),
            Some("/port"),
        ),
    ] {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let reply = request(&r, "POST", "/mcp", call.to_string(), 200).await;
        let result = &reply["result"];
        assert_eq!(result["isError"], true, "{name}: {reply}");
        let text = result["content"][0]["text"].as_str().unwrap();
        let e: Value = serde_json::from_str(text).unwrap_or_else(|_| panic!("{name}: {text}"));
        assert_eq!(e["code"], "invalid_argument", "{name}: {e}");
        if let Some(pointer) = pointer {
            assert_eq!(e["pointer"], pointer, "{name}: {e}");
        }
    }
    let status = request(&r, "POST", "/api/v1/input/status", "{}", 200).await;
    assert_eq!(status["state"]["buttons"], json!(["A"]));
    assert_eq!(status["pending_commands"], 0);
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn observation_rejects_invalid_options_before_accessing_the_device() {
    let (_, r, input_worker) = fixture();
    for (body, pointer) in [
        (r#"{"format":{"raw":null}}"#, "/format"),
        (r#"{"max_width":0}"#, "/max_width"),
        (r#"{"max_width":1.0}"#, "/max_width"),
        (r#"{"wait_us":"0"}"#, "/wait_us"),
        (r#"{"max_height":0}"#, "/max_height"),
        (r#"{"after_us":-1}"#, "/after_us"),
    ] {
        let p = request(&r, "POST", "/api/v1/video/observe", body, 400).await;
        assert_eq!(p["code"], "invalid_argument");
        assert_eq!(p["pointer"], pointer);
    }
    input_worker.begin_shutdown().await.unwrap();
}

// 生の JSON を渡し、数値が送信前に正規化されないようにする。
async fn dispatch_raw(r: &Router, mcp: bool, raw: &str, status: u16) -> Value {
    if !mcp {
        return request(r, "POST", "/api/v1/input/dispatch", raw.to_owned(), status).await;
    }
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"dispatch","arguments":{raw}}}}}"#
    );
    let reply = request(r, "POST", "/mcp", call, 200).await;
    let result = &reply["result"];
    assert_eq!(result["isError"], status != 200, "{reply}");
    if status == 200 {
        result["structuredContent"].clone()
    } else {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

#[tokio::test]
async fn dispatch_distinguishes_configuration_limits_from_temporary_capacity() {
    let (s, r, worker) = fixture_with_capacity(1);
    s.input.connect(input::Target::Mock).await.unwrap();
    let held = json!({"commands":[{"patch":{"press":["A"]},"hold_us":100}]});
    let rows = json!({"commands":vec![json!({"replace":{}}); s.c.max_commands + 1]});
    for args in [held, rows] {
        let http = dispatch_raw(&r, false, &args.to_string(), 400).await;
        assert_eq!(http["code"], "command_limit_exceeded");
        assert_eq!(http["pointer"], "/commands");
        assert_eq!(dispatch_raw(&r, true, &args.to_string(), 400).await, http);
    }
    let before = json!(s.input.status().await.unwrap());
    assert_eq!(before["pending_commands"], 0);
    assert_eq!(before["state"]["buttons"], json!([]));
    let future = json!({"commands":[{"replace":{}}],"start_us":i64::MAX}).to_string();
    dispatch_raw(&r, false, &future, 200).await;
    let http = dispatch_raw(&r, false, &future, 409).await;
    assert_eq!(http["code"], "queue_full");
    assert_eq!(dispatch_raw(&r, true, &future, 409).await, http);
    assert_eq!(s.input.stop().await.unwrap().cancelled, 1);
    dispatch_raw(&r, true, &future, 200).await;
    assert_eq!(worker.begin_shutdown().await.unwrap().cancelled, 1);
}

#[tokio::test]
async fn dispatch_preserves_integer_tokens_and_checks_arguments_before_capacity() {
    let (_, r, input_worker) = fixture_with_capacity(1);
    let invalid = r#"{"commands":[{"patch":{"left":[101,0]}}]}"#;
    for mcp in [false, true] {
        assert_eq!(
            dispatch_raw(&r, mcp, invalid, 400).await["pointer"],
            "/commands/0/patch/left/0"
        );
    }
    request(
        &r,
        "POST",
        "/api/v1/input/connect",
        r#"{"device":"mock"}"#,
        200,
    )
    .await;
    for mcp in [false, true] {
        for n in [9007199254740993i64, i64::MAX] {
            let valid = json!({"commands":[{"replace":{}}],"start_us":n}).to_string();
            assert_eq!(dispatch_raw(&r, mcp, &valid, 200).await["start_us"], n);
            let before = request(&r, "POST", "/api/v1/input/status", "{}", 200).await;
            assert_eq!(before["pending_commands"], 1);
            assert_eq!(
                dispatch_raw(&r, mcp, invalid, 400).await["pointer"],
                "/commands/0/patch/left/0"
            );
            for token in [
                "-0",
                "1.0",
                "1e0",
                "9007199254740993.0",
                "9223372036854775808",
                r#""1""#,
            ] {
                let raw = format!(r#"{{"commands":[{{"replace":{{}}}}],"start_us":{token}}}"#);
                let p = dispatch_raw(&r, mcp, &raw, 400).await;
                assert_eq!(p["code"], "invalid_argument");
                assert_eq!(p["pointer"], "/start_us");
            }
            assert_eq!(
                request(&r, "POST", "/api/v1/input/status", "{}", 200).await,
                before
            );
            request(&r, "POST", "/api/v1/input/stop", "{}", 200).await;
        }
    }
    input_worker.begin_shutdown().await.unwrap();
}
