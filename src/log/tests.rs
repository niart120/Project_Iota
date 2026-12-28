use super::writer::prune;
use super::*;
use serde_json::Value;
use std::{
    fs::{self, File},
    path::PathBuf,
};

fn sandbox(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "iota-test-{label}-{}-{}",
        std::process::id(),
        OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    fs::create_dir(&path).unwrap();
    path
}

async fn diagnostics(level: Level, run: impl AsyncFnOnce(axum::Router)) -> Vec<Value> {
    let root = sandbox("diagnostics");
    let settings = Settings {
        path: root.clone(),
        level,
        ..Settings::default()
    };
    let (log, writer) = Log::start(settings);
    let (app, worker) = crate::server(crate::Config::default(), log);
    run(crate::api::router(app)).await;
    worker.begin_shutdown().await.unwrap();
    finish(writer).await.unwrap();
    let mut entries = Vec::new();
    for dir in fs::read_dir(&root).unwrap() {
        let path = dir.unwrap().path().join("diagnostics.jsonl");
        for line in fs::read_to_string(path).unwrap().lines() {
            entries.push(serde_json::from_str::<Value>(line).unwrap()["data"].take());
        }
    }
    fs::remove_dir_all(root).unwrap();
    entries
}

#[tokio::test]
async fn diagnostics_http_errors_include_transport_rejections_once() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let entries = diagnostics(Level::Info, async |router| {
        let bad_accept = Request::post("/mcp")
            .header("host", "localhost:8000")
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = router.clone().oneshot(bad_accept).await.unwrap();
        assert_eq!(response.status(), 406);
        crate::tests::request(&router, "POST", "/api/v1/clock", "{}", 200).await;
        crate::tests::request(&router, "POST", "/api/v1/video/observe", "{}", 409).await;
    })
    .await;
    assert_eq!(entries.len(), 2, "{entries:?}");
    for (row, fields) in entries.iter().zip([
        ["POST", "/mcp", "406"],
        ["POST", "/api/v1/video/observe", "disconnected"],
    ]) {
        assert_eq!(row["level"], "warn");
        assert!(
            fields
                .iter()
                .all(|field| row["message"].as_str().unwrap().contains(field))
        );
    }
}

#[tokio::test]
async fn diagnostics_mcp_distinguish_rpc_arguments_and_tool_failures() {
    use crate::tests::{request, tool};
    use serde_json::json;

    let entries = diagnostics(Level::Info, async |router| {
        let unknown = json!({"jsonrpc":"2.0", "method":"tools/call", "id":1,
            "params":{"name":"not_registered","arguments":{"other":"private_value"}}});
        let reply = request(&router, "POST", "/mcp", unknown.to_string(), 200).await;
        assert_eq!(reply["error"]["code"], -32602);
        for (name, args, code) in [
            ("clock", json!({"extra":1}), "invalid_argument"),
            ("observe", json!({}), "disconnected"),
        ] {
            let reply = tool(&router, name, args).await;
            assert_eq!(reply["isError"], true);
            assert!(reply.get("structuredContent").is_none());
            let problem: Value =
                serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(problem["code"], code);
        }
    })
    .await;
    assert_eq!(entries.len(), 3, "{entries:?}");
    for (row, (name, code)) in entries.iter().zip([
        ("not_registered", "-32602"),
        ("clock", "invalid_argument"),
        ("observe", "disconnected"),
    ]) {
        assert_eq!(row["level"], "warn");
        let message = row["message"].as_str().unwrap();
        assert!(
            message.contains(name) && message.contains(code),
            "{message}"
        );
        assert!(!message.contains("private_value") && !message.contains("urn:iota:"));
    }
}

#[tokio::test]
async fn diagnostics_missing_history_has_the_same_level_on_both_interfaces() {
    for level in [Level::Info, Level::Warn, Level::Off] {
        let entries = diagnostics(level, async |router| {
            let body = serde_json::json!({"request_id":"gone"});
            crate::tests::request(&router, "POST", "/api/v1/input/poll", body.to_string(), 404)
                .await;
            let reply = crate::tests::tool(&router, "poll", body).await;
            assert_eq!(reply["isError"], true);
            assert!(reply.get("structuredContent").is_none());
        })
        .await;
        assert_eq!(
            entries.len(),
            if level == Level::Info { 2 } else { 0 },
            "{entries:?}"
        );
        for row in entries {
            assert_eq!(row["level"], "info");
            assert!(
                row["message"]
                    .as_str()
                    .unwrap()
                    .contains("request_not_found")
            );
        }
    }
}

#[test]
fn configured_threshold_filters_diagnostics_at_each_level() {
    for (config, expected) in [
        ("", &["error", "warn", "info"][..]),
        ("level='info'", &["error", "warn", "info"]),
        ("level='warn'", &["error", "warn"]),
        ("level='error'", &["error"]),
        ("level='off'", &[]),
    ] {
        let root = sandbox("threshold");
        let mut settings: Settings = toml::from_str(config).unwrap();
        settings.path = root.clone();
        // 診断が無効でもアクセス記録は残る。
        settings.access = true;
        let (log, writer) = Log::start(settings);
        log.error("failure");
        log.warn("warning");
        log.info("start");
        log.access(now(), "/mcp", 200);
        drop(log);
        writer.join().unwrap();
        let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
        assert!(dir.join("access.jsonl").is_file());
        let path = dir.join("diagnostics.jsonl");
        if expected.is_empty() {
            assert!(!path.exists());
        } else {
            let levels: Vec<Value> = fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()["data"]["level"].take())
                .collect();
            assert_eq!(levels, expected, "{config}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn diagnostic_level_rejects_non_string_and_unknown_values_during_decoding() {
    for value in [
        "'INFO'",
        "'debug'",
        "'warning'",
        "''",
        "1",
        "true",
        "{info={}}",
    ] {
        let config = format!("[log]\nlevel={value}");
        assert!(toml::from_str::<crate::Config>(&config).is_err(), "{value}");
    }
}

#[test]
fn filtered_diagnostics_do_not_format_the_message() {
    let root = sandbox("filtered");
    let (log, writer) = Log::start(Settings {
        path: root.clone(),
        level: Level::Error,
        ..Settings::default()
    });
    let skipped = std::fmt::from_fn(|_| panic!("filtered message was formatted"));
    log.info(format_args!("start: {skipped}"));
    log.warn(skipped);
    log.error(format_args!("device {}", 7));
    drop(log);
    writer.join().unwrap();
    let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let row: Value =
        serde_json::from_slice(&fs::read(run.join("diagnostics.jsonl")).unwrap()).unwrap();
    assert_eq!(row["data"]["message"], "device 7");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn no_output_creates_no_run() {
    let root = sandbox("empty");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        level: Level::Off,
        ..Settings::default()
    });
    log.error("disabled");
    log.access(now(), "/mcp", 200);
    drop(log);
    worker.join().unwrap();
    assert!(fs::read_dir(&root).unwrap().next().is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rotation_keeps_multiline_messages_intact_and_drains_the_queue() {
    let root = sandbox("lines");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        diagnostics_bytes: 1,
        access: true,
        ..Settings::default()
    });
    let long = "機器の異常\n\"details\"";
    log.error(long);
    for n in 1..=256 {
        log.access(n, "/mcp", 200);
    }
    log.info("end");
    drop(log);
    worker.join().unwrap();
    let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    for (name, text) in [("diagnostics.1.jsonl", long), ("diagnostics.jsonl", "end")] {
        let data = fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(data.lines().count(), 1);
        let row: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(row["data"]["message"], text);
    }
    let data = fs::read_to_string(dir.join("access.jsonl")).unwrap();
    assert_eq!(data.lines().count(), 256);
    for (i, line) in data.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        assert_eq!(row["data"]["kind"], "access");
        assert_eq!(row["data"]["value"]["requested_us"], i + 1);
    }
    assert!(dir.join(".finished").is_file());
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn server_failures_reach_the_log_before_its_sender_is_dropped() {
    const CHILD: &str = "IOTA_TEST_SERVER_FAILURE";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "log::tests::server_failures_reach_the_log_before_its_sender_is_dropped",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stderr
                .lines()
                .filter(|s| s.contains("injected-io line"))
                .count(),
            3,
            "{stderr}"
        );
        assert_eq!(stderr.matches("[error]").count(), 2, "{stderr}");
        return;
    }
    for (early, level) in [
        (true, Level::Info),
        (false, Level::Error),
        (true, Level::Off),
    ] {
        let root = sandbox("server");
        let mut config = crate::Config::default();
        config.log.path = root.clone();
        config.log.level = level;
        let (log, writer) = Log::start(config.log.clone());
        let (app, input) = crate::server(config, log);
        let closing = app.closing.clone();
        let http = tokio::spawn(async move {
            if !early {
                closing.cancelled().await;
            }
            Err(io::Error::other("injected-io\nline"))
        });
        let signal = async {
            if early {
                std::future::pending::<()>().await;
            }
        };
        let (watchdog, code) = crate::supervise(
            app,
            input,
            writer,
            http,
            crate::CancellationToken::new(),
            signal,
        )
        .await;
        watchdog.finish();
        assert_eq!(code, std::process::ExitCode::FAILURE);
        if level == Level::Off {
            fs::remove_dir(root).unwrap();
            continue;
        }
        let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
        assert!(dir.join(".finished").exists());
        let data = fs::read_to_string(dir.join("diagnostics.jsonl")).unwrap();
        let errors: Vec<_> = data
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["data"].take())
            .filter(|row| row["level"] == "error")
            .collect();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(errors.len(), 1, "{data}");
        assert!(
            errors[0]["message"]
                .as_str()
                .unwrap()
                .contains("injected-io")
        );
    }
}

#[tokio::test]
async fn finish_reports_writer_panic() {
    let writer = thread::spawn(|| panic!("injected log failure"));
    assert!(finish(writer).await.is_err());
}

#[tokio::test]
async fn last_sender_can_still_record_before_the_run_is_finalized() {
    let root = sandbox("last");
    let (log, writer) = Log::start(Settings {
        path: root.clone(),
        access: true,
        ..Settings::default()
    });
    let last = log.clone();
    log.info("shutdown");
    drop(log);
    let mut finishing = std::pin::pin!(finish(writer));
    assert!(futures_util::poll!(&mut finishing).is_pending());
    last.access(now(), "/mcp", 200);
    drop(last);
    finishing.await.unwrap();
    let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    assert!(dir.join(".finished").exists());
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join("access.jsonl")).unwrap()).unwrap();
    assert_eq!(record["data"]["value"]["path"], "/mcp");
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn recording_failure_is_visible_without_blocking_input() {
    use crate::tests::request;
    let root = sandbox("collision");
    let mut config = crate::Config {
        input: Some(crate::input::Target::Mock),
        ..crate::Config::default()
    };
    config.log.path = root.join("file");
    File::create_new(&config.log.path).unwrap();
    let (log, writer) = Log::start(config.log.clone());
    let (app, input) = crate::server(config, log);
    let router = crate::api::router(app.clone());
    app.input.connect(crate::input::Target::Mock).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let status = request(&router, "POST", "/api/v1/status", "{}", 200).await;
            if status["recording_errors"]["diagnostics"].is_string() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("記録障害が status に反映されなかった");
    let reply = request(
        &router,
        "POST",
        "/api/v1/input/act",
        r#"{"commands":[{"patch":{"press":["A"]}}]}"#,
        200,
    )
    .await;
    assert_eq!(reply["sent"], 1);
    input.begin_shutdown().await.unwrap();
    drop((router, app));
    finish(writer).await.unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn shutdown_records_neutral_after_cancelling_held_input() {
    use crate::tests::request;
    let root = sandbox("shutdown");
    let mut config = crate::Config {
        input: Some(crate::input::Target::Mock),
        ..crate::Config::default()
    };
    config.log.path = root.clone();
    config.log.execution = true;
    let (log, writer) = Log::start(config.log.clone());
    let (app, input) = crate::server(config, log);
    app.input.connect(crate::input::Target::Mock).await.unwrap();
    let router = crate::api::router(app.clone());
    let pending = tokio::spawn(async move {
        request(
            &router,
            "POST",
            "/api/v1/input/act",
            r#"{"commands":[{"patch":{"press":["A"]},"hold_us":60000000}]}"#,
            200,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while serde_json::json!(app.input.status().await.unwrap())["pending_commands"] != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(input.begin_shutdown().await.unwrap().cancelled, 1);
    let result = pending.await.unwrap();
    assert_eq!(result["reason"]["code"], "shutdown");
    assert_eq!(result["sent"], 1);
    drop(app);
    finish(writer).await.unwrap();
    let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let events = fs::read_to_string(run.join("events.jsonl")).unwrap();
    let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    let release = &last["data"]["value"];
    assert_eq!(release["reason"], "shutdown");
    assert_eq!(release["state"]["buttons"], serde_json::json!([]));
    assert!(release["error"].is_null());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cleanup_failure_reaches_stderr_after_recording_stops() {
    const CHILD: &str = "IOTA_TEST_LOG_CLEANUP";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "log::tests::cleanup_failure_reaches_stderr_after_recording_stops",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 2, "{stderr}");
        assert!(!stderr.contains(['\r', '\x1b']), "{stderr}");
        assert!(
            stderr.lines().last().unwrap().starts_with("cleanup:"),
            "{stderr}"
        );
        return;
    }
    let root = sandbox("cleanup");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        ..Settings::default()
    });
    let marker = "probe\r\n\x1b[31mcontinued";
    log.warn(marker);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let dir = loop {
        if let Some(entry) = fs::read_dir(&root).unwrap().next() {
            break entry.unwrap().path();
        }
        assert!(std::time::Instant::now() < deadline);
        thread::yield_now();
    };
    fs::create_dir(dir.join(".finished")).unwrap();
    drop(log);
    worker.join().unwrap();
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join("diagnostics.jsonl")).unwrap()).unwrap();
    assert_eq!(record["data"]["message"], marker);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn disabled_outputs_are_not_reported_when_parent_is_not_a_directory() {
    let root = sandbox("parent");
    let path = root.join("file");
    File::create_new(&path).unwrap();
    let (log, worker) = Log::start(Settings {
        path,
        level: Level::Off,
        access: true,
        ..Settings::default()
    });
    log.access(now(), "/mcp", 200);
    let errors = log.errors.clone();
    drop(log);
    worker.join().unwrap();
    let errors = errors.lock().unwrap();
    assert!(errors.contains_key("access"));
    assert_eq!(errors.len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn failed_observation_keeps_the_api_error_without_an_image() {
    let root = sandbox("observation");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        level: Level::Off,
        observation: true,
        images: true,
        ..Settings::default()
    });
    let (app, input_worker) = crate::server(crate::Config::default(), log);
    let router = crate::api::router(app.clone());
    let error = crate::tests::request(&router, "POST", "/api/v1/video/observe", "{}", 409).await;
    input_worker.begin_shutdown().await.unwrap();
    drop((router, app));
    finish(worker).await.unwrap();
    let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let event: Value =
        serde_json::from_slice(&fs::read(run.join("events.jsonl")).unwrap()).unwrap();
    assert_eq!(event["data"]["kind"], "observation");
    let v = &event["data"]["value"];
    assert!(v["observation_id"].is_u64() && v["requested_us"].is_i64());
    assert_eq!(v.get("request_id"), Some(&Value::Null));
    assert_eq!(v["error"], error["code"]);
    assert!(v.get("image").is_none() && v.get("at_us").is_none());
    assert!(!run.join("images").exists());
    fs::remove_dir_all(root).unwrap();
}

fn picture(log: &Log, id: u64) {
    log.picture(
        &Metadata {
            generation: crate::ids::generation(1),
            observation_id: id,
            request_id: None,
            requested_us: 0,
            at_us: 0,
            width: 1,
            height: 1,
        },
        &Image::Raw(crate::media::Frame {
            width: 1,
            height: 1,
            at_us: 0,
            bgr: bytes::Bytes::from_static(&[12, 34, 56]),
        }),
    );
}

#[test]
fn picture_and_observation_can_be_enabled_independently() {
    for images in [true, false] {
        let root = sandbox("independent");
        let (log, worker) = Log::start(Settings {
            path: root.clone(),
            images,
            observation: !images,
            ..Settings::default()
        });
        picture(&log, 7);
        drop(log);
        worker.join().unwrap();
        let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
        let image = run.join("images/7.png");
        let events = run.join("events.jsonl");
        if images {
            assert!(!events.exists());
            assert!(fs::read(image).unwrap().starts_with(b"\x89PNG"));
        } else {
            assert!(!image.exists());
            let record: Value = serde_json::from_slice(&fs::read(events).unwrap()).unwrap();
            let value = &record["data"]["value"];
            assert_eq!(value["observation_id"], 7);
            assert_eq!(value["generation"], crate::ids::generation(1));
            assert!(value.get("image").is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn image_collision_stops_only_images_without_retry() {
    let root = sandbox("images");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        images: true,
        observation: true,
        events_bytes: 1,
        files: 1, // 診断・アクセスログの保持数はイベントには適用しない。
        ..Settings::default()
    });
    for id in [1, 1, 2] {
        picture(&log, id);
    }
    let errors = log.errors.clone();
    drop(log);
    worker.join().unwrap();
    let errors = errors.lock().unwrap();
    assert!(errors.contains_key("images"));
    assert_eq!(errors.len(), 1);
    let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    assert!(run.join("images/1.png").is_file());
    assert!(!run.join("images/2.png").exists());
    for (name, id) in [
        ("events.1.jsonl", 1),
        ("events.2.jsonl", 1),
        ("events.jsonl", 2),
    ] {
        let line = fs::read(run.join(name)).unwrap();
        let event: Value = serde_json::from_slice(&line).unwrap();
        assert!(event["utc"].is_string());
        assert!(event["at_us"].is_i64());
        assert_eq!(event["data"]["kind"], "observation");
        assert_eq!(event["data"]["value"]["image"], format!("images/{id}.png"));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rotation_keeps_current_and_previous_file() {
    let root = sandbox("rotate");
    let (log, worker) = Log::start(Settings {
        path: root.clone(),
        access: true,
        files: 2,
        access_bytes: 1,
        ..Settings::default()
    });
    for id in 1..=3 {
        log.access(id, "/mcp", 200);
    }
    drop(log);
    worker.join().unwrap();
    let run = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    assert!(!run.join("access.1.jsonl").exists());
    for (name, id) in [("access.2.jsonl", 2), ("access.jsonl", 3)] {
        let line = fs::read(run.join(name)).unwrap();
        let event: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(event["data"]["value"]["requested_us"], id);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pruning_protects_active_runs_events_images_and_unrelated_files() {
    let root = sandbox("prune");
    let old = root.join("iota-9-12");
    let fresh = root.join("iota-10-16");
    let active = root.join("iota-1-10");
    let unrelated = root.join("iota-example");
    let logs = ["diagnostics.jsonl", "access.12.jsonl"];
    let keep = [
        "events.12.jsonl",
        "images/1.png",
        "access.note.jsonl",
        "diagnostics..jsonl",
    ];
    for dir in [&old, &fresh, &active, &unrelated] {
        fs::create_dir_all(dir.join("images")).unwrap();
        if dir != &active {
            File::create_new(dir.join(".finished")).unwrap();
        }
        for name in logs.into_iter().chain(keep) {
            File::create_new(dir.join(name)).unwrap();
        }
    }
    prune(&root, 1).unwrap();
    for name in logs {
        assert!(!old.join(name).exists());
        for dir in [&active, &fresh, &unrelated] {
            assert!(dir.join(name).is_file());
        }
    }
    for name in keep {
        assert!(old.join(name).is_file());
    }
    fs::remove_dir_all(root).unwrap();
}
