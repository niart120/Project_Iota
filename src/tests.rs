mod instance;
mod transport;

use super::*;
use axum::Router;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;

#[test]
fn default_port_with_no_config_or_omitted_port() {
    assert_eq!(Config::load(None).unwrap().port, 10740);
    let empty = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(
        Config::load(Some(empty.path().to_owned())).unwrap().port,
        10740
    );
}

#[tokio::test]
async fn video_stream_codec_defaults_to_avc_and_accepts_hevc() {
    let file = tempfile::NamedTempFile::new().unwrap();
    for (settings, expected) in [("", "h264"), ("codec='h265'", "h265")] {
        std::fs::write(file.path(), format!("[video_stream]\n{settings}")).unwrap();
        let c = Config::load(Some(file.path().to_owned())).unwrap();
        let (s, r, worker) = fixture_with(|config| config.video_stream = c.video_stream);
        request(
            &r,
            "POST",
            "/api/v1/video/connect",
            r#"{"device":"mock"}"#,
            200,
        )
        .await;
        let format = request(&r, "POST", "/api/v1/video/format", "{}", 200).await;
        assert_eq!(format["codec"], expected);
        assert_eq!(format["pixel_format"], "bgr24");
        s.media.shutdown_all().await.unwrap();
        worker.begin_shutdown().await.unwrap();
    }
}

#[test]
fn video_stream_settings_are_validated_at_startup() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let read = |s: &str| {
        std::fs::write(file.path(), format!("[video_stream]\n{s}")).unwrap();
        Config::load(Some(file.path().to_owned()))
    };
    for bitrate in [1_000_000, 8_000_000, 50_000_000] {
        let c = read(&format!("codec='h264'\nbitrate_bps={bitrate}")).unwrap();
        assert_eq!(c.video_stream.bitrate_bps, bitrate);
    }
    for s in [
        "codec='av1'",
        "codec={h264={}}",
        "bitrate_bps=999999",
        "bitrate_bps=50000001",
        "bitrate=16",
    ] {
        assert!(read(s).is_err(), "{s}");
    }
}

#[test]
fn configured_video_mode_requires_generic_video() {
    let config = tempfile::NamedTempFile::new().unwrap();
    let read = |s: &str| {
        std::fs::write(config.path(), s).unwrap();
        Config::load(Some(config.path().to_owned()))
    };
    for s in [
        "video_mode = { width = 640 }",
        "video = 'mock'\nvideo_mode = { height = 480 }",
        "video_mode = { fps = { numerator = 1, denominator = 0 } }",
    ] {
        assert!(read(s).is_err());
    }
    #[cfg(windows)]
    assert!(read("video='camera:test'\nvideo_mode = { format = 'YUYV', fps = {numerator=60000,denominator=1001} }").is_ok());
}

#[track_caller]
pub(crate) fn run_dir(root: &tempfile::TempDir) -> std::path::PathBuf {
    let mut entries = std::fs::read_dir(root).unwrap();
    let dir = entries
        .next()
        .expect("記録ディレクトリがありません")
        .unwrap()
        .path();
    assert!(
        entries.next().is_none(),
        "起動ごとに作成するディレクトリは1つです"
    );
    dir
}

pub(crate) fn default_host() -> String {
    format!("localhost:{}", Config::default().port)
}

pub(crate) fn fixture() -> (App, Router, input::InputWorker) {
    fixture_with(|_| {})
}
fn fixture_with(configure: impl FnOnce(&mut Config)) -> (App, Router, input::InputWorker) {
    let mut c = Config {
        input: Some(crate::input::Target::Mock),
        video: Some("mock".into()),
        mock_width: 32,
        mock_height: 24,
        ..Config::default()
    };
    configure(&mut c);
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
                .header("host", default_host())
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
    let result = tool(
        &r,
        "poll",
        json!({"request_id":reply["request_id"],"wait_us":1000000}),
    )
    .await;
    let report: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["input"]["status"], "completed");
    assert_eq!(report["captures"][0]["slot"], "latest");
    assert_eq!(report["captures"][0]["error"]["code"], "disconnected");
    assert_eq!(report, result["structuredContent"]);
    assert!(report["input"].get("sent_us").is_none());
    assert_eq!(result["_meta"]["sent_us"].as_array().unwrap().len(), 1);
    assert_eq!(result["isError"], false);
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
async fn mcp_tool_policies_and_unknown_arguments() {
    let (_, r, input_worker) = fixture();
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
        let name = tool["name"].as_str().unwrap();
        assert!(names.insert(name), "{name}");
        if matches!(name, "observe" | "act_and_observe") {
            assert!(tool.get("outputSchema").is_none(), "{name}");
        } else {
            assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        }
        let read_only = matches!(
            name,
            "observe" | "poll" | "status" | "clock" | "list_devices" | "list_video_modes"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        assert_eq!(tool["annotations"]["destructiveHint"], !read_only, "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        let reply = self::tool(&r, name, json!({"unknown":true})).await;
        assert_eq!(reply["isError"], true, "{name}");
    }
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_capture_keeps_timing_out_of_content() {
    let (s, r, input_worker) = fixture();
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
    // 接続成功時にはまだ最初の画像が届いていない場合がある。
    s.media.snapshot(Some(0), 1_000_000).await.unwrap();
    let result = tool(
        &r,
        "act_and_observe",
        json!({"commands":[{"replace":{}}],"max_width":16}),
    )
    .await;
    assert!(result.get("structuredContent").is_none());
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["mimeType"], "image/png");
    assert!(!content[0]["data"].as_str().unwrap().is_empty());
    let meta = &result["_meta"];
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

#[track_caller]
pub(crate) fn mcp_problem(reply: &Value) -> Value {
    assert_eq!(reply["isError"], true, "{reply}");
    serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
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
    let mcp = mcp_problem(&result);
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
    let mcp = mcp_problem(&reply);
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
    let origin = format!("http://{}", default_host());
    for (origin, accept, expected) in [
        (origin.as_str(), "text/plain", 406),
        ("http://example.org", ACCEPT, 403),
        (origin.as_str(), ACCEPT, 200),
    ] {
        let res = r
            .clone()
            .oneshot(
                Request::post("/mcp")
                    .header("host", default_host())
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
    let unknown = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"unknown","arguments":{}}});
    let reply = request(&r, "POST", "/mcp", unknown.to_string(), 200).await;
    assert_eq!(reply["error"]["code"], -32602);
    input_worker.begin_shutdown().await.unwrap();
}

async fn mcp_request(r: &Router, version: &str, method: &str) -> Value {
    let mut req = Request::post("/mcp")
        .header("host", default_host())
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
async fn server_reports_platform_and_its_monotonic_clock() {
    let (_, r, worker) = fixture();
    let status = request(&r, "POST", "/api/v1/status", "{}", 200).await;
    assert_eq!(status["os"], std::env::consts::OS);
    assert_eq!(status["arch"], std::env::consts::ARCH);
    let start = now();
    let reply = request(&r, "POST", "/api/v1/clock", "{}", 200).await;
    assert!((start..=now()).contains(&reply["now_us"].as_i64().unwrap()));
    assert_eq!(
        reply["clock"],
        if cfg!(windows) {
            "QPC"
        } else {
            "CLOCK_MONOTONIC"
        }
    );
    worker.begin_shutdown().await.unwrap();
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
    assert_eq!(result["structuredContent"]["clock"], clock::NAME);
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
    assert!(!baseline.is_empty());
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
async fn capture_limit_counts_the_final_slot_and_rejects_before_input() {
    let (s, r, worker) = fixture_with(|c| c.max_captures = 2);
    s.input.connect(input::Target::Mock).await.unwrap();
    // 映像が未接続でも撮影枠は消費する。
    let accepted = tool(
        &r,
        "act_and_observe",
        json!({
            "start_us":0, "commands":[{"offset_us":2,"patch":{"press":["A"]}}],
            "capture_offsets_us":[0]
        }),
    )
    .await;
    let result = &accepted["structuredContent"];
    assert_eq!(result["input"]["status"], "completed", "{accepted}");
    assert_eq!(result["captures"].as_array().unwrap().len(), 2);
    let rejected = tool(
        &r,
        "act_and_observe",
        json!({
            "start_us":0, "commands":[{"offset_us":2,"replace":{}}],
            "capture_offsets_us":[0,1]
        }),
    )
    .await;
    let error = mcp_problem(&rejected);
    assert_eq!(error["code"], "capture_limit_exceeded");
    assert_eq!(error["pointer"], "/capture_offsets_us");
    let status = request(&r, "POST", "/api/v1/input/status", "{}", 200).await;
    assert_eq!(status["state"]["buttons"], json!(["A"]));
    assert_eq!(status["pending_commands"], 0);
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_rejects_invalid_arguments_before_side_effects() {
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
        let result = tool(&r, name, arguments).await;
        let e = mcp_problem(&result);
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
    request(
        &r,
        "POST",
        "/api/v1/video/observe",
        r#"{"format":"raw","max_width":1,"after_us":1}"#,
        409,
    )
    .await;
    for (body, pointer) in [
        (r#"{"format":{"raw":null}}"#, "/format"),
        (r#"{"format":"png","max_height":null}"#, "/max_height"),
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
    if status == 200 {
        assert_eq!(result["isError"], false, "{reply}");
        result["structuredContent"].clone()
    } else {
        mcp_problem(result)
    }
}

#[tokio::test]
async fn configured_wait_limit_applies_to_poll_and_observe_but_not_act() {
    let (s, r, worker) = fixture_with(|c| c.wait_us = 1);
    connect(&s).await;
    let receipt = dispatch_raw(
        &r,
        false,
        &json!({"start_us":i64::MAX,"commands":[{"replace":{}}]}).to_string(),
        200,
    )
    .await;
    let id = &receipt["request_id"];
    for (tool_name, path, mut args) in [
        ("poll", "/api/v1/input/poll", json!({"request_id":id})),
        (
            "observe",
            "/api/v1/video/observe",
            json!({"after_us":i64::MAX}),
        ),
    ] {
        args["wait_us"] = json!(2);
        let http = request(&r, "POST", path, args.to_string(), 400).await;
        assert_eq!(http["code"], "invalid_argument");
        assert_eq!(http["pointer"], "/wait_us");
        let mcp = tool(&r, tool_name, args).await;
        assert_eq!(mcp_problem(&mcp), http);
    }
    let poll = tool(&r, "poll", json!({"request_id":id, "wait_us":1})).await;
    assert_eq!(poll["structuredContent"]["input"]["status"], "pending");
    let observation = request(
        &r,
        "POST",
        "/api/v1/video/observe",
        json!({"after_us":i64::MAX, "wait_us":1}).to_string(),
        409,
    )
    .await;
    assert_eq!(observation["code"], "frame_not_ready");
    let report = request(
        &r,
        "POST",
        "/api/v1/input/act",
        r#"{"commands":[{"offset_us":5000,"replace":{}}]}"#,
        200,
    )
    .await;
    assert_eq!(report["status"], "completed");
    assert!(report["sent_us"][0].as_i64().unwrap() >= report["start_us"].as_i64().unwrap() + 5000);
    worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn invalid_media_device_points_to_the_same_field_on_both_transports() {
    let (_, r, worker) = fixture();
    for kind in ["video", "audio"] {
        let http = request(
            &r,
            "POST",
            &format!("/api/v1/{kind}/connect"),
            r#"{"device":"invalid"}"#,
            400,
        )
        .await;
        let mcp = tool(
            &r,
            "connect_device",
            json!({"kind":kind,"device":"invalid"}),
        )
        .await;
        assert_eq!(mcp_problem(&mcp), http);
        assert_eq!(http["code"], "invalid_argument");
        assert_eq!(http["pointer"], "/device");
    }
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatch_distinguishes_configuration_limits_from_temporary_capacity() {
    let (s, r, worker) = fixture_with(|c| c.max_pending = 1);
    s.input.connect(input::Target::Mock).await.unwrap();
    let held = json!({"commands":[{"patch":{"press":["A"]},"hold_us":100}]});
    let status = request(&r, "POST", "/api/v1/status", "{}", 200).await;
    let mcp = tool(&r, "status", json!({})).await;
    assert_eq!(status["limits"], mcp["structuredContent"]["limits"]);
    assert_eq!(status["limits"]["max_commands"], 1);
    // 行数だけで上限超過と判定できる場合は、各行を解析しない。
    let rows = json!({"commands":[{"replace":{}},{"patch":{"left":[101,0]}}]});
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
    let (_, r, input_worker) = fixture_with(|c| c.max_pending = 1);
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
