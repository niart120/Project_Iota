//! 取得元のデータと終了を制御し、HTTP / MCP は共通のルーターを通す。
use super::*;
use crate::{
    Config, api, server,
    tests::{mcp_problem, request, response, tool},
};
use axum::{Router, body::BodyDataStream};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fs;

async fn disconnect_error(r: &Router, mcp: bool) -> Value {
    if mcp {
        let reply = tool(r, "disconnect_device", json!({"kind":"video"})).await;
        mcp_problem(&reply)
    } else {
        request(r, "POST", "/api/v1/video/disconnect", "{}", 503).await
    }
}

fn check_rgb(png_bytes: &[u8], size: (u32, u32), expected: &[u8]) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png_bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; expected.len()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), size);
    assert_eq!(info.color_type, png::ColorType::Rgb);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    assert_eq!(pixels, expected);
}

#[tokio::test]
async fn raw_png_mcp_and_recordings_preserve_pixels_and_capture_identity() {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.log.path = root.path().to_owned();
    config.log.images = true;
    config.log.observation = true;
    let (log, writer) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let router = api::router(app.clone());
    let (session, worker) = reserve(&app.media, Kind::Video, "mock");
    session.track.open(Format::Video {
        width: 5,
        height: 4,
        fps: 60.0,
    });
    session.track.push(123, Bytes::from_iter(0..60));
    // 5×4 → 3×2 では x = 0, 1, 3 と y = 0, 2 を選ぶ。
    let bgr = [
        0, 1, 2, 3, 4, 5, 9, 10, 11, 30, 31, 32, 33, 34, 35, 39, 40, 41,
    ];
    let rgb = [
        2, 1, 0, 5, 4, 3, 11, 10, 9, 32, 31, 30, 35, 34, 33, 41, 40, 39,
    ];
    let generation = crate::ids::generation(session.track.generation);
    let path = "/api/v1/video/observe";
    let mut returned = vec![];
    for (args, mime) in [
        (
            r#"{"max_width":3,"format":"raw"}"#,
            "application/octet-stream",
        ),
        (r#"{"max_width":3}"#, "image/png"),
    ] {
        let reply = response(&router, "POST", path, args, 200).await;
        let headers = reply.headers();
        assert_eq!(headers["content-type"], mime);
        assert_eq!(headers["x-iota-generation"], generation);
        assert_eq!(headers["x-iota-at-us"], "123");
        assert_eq!(headers["x-iota-width"], "3");
        assert_eq!(headers["x-iota-height"], "2");
        returned.push(axum::body::to_bytes(reply.into_body(), 4096).await.unwrap());
    }
    assert_eq!(&returned[0][..], &bgr);
    check_rgb(&returned[1], (3, 2), &rgb);

    let reply = tool(&router, "observe", json!({"max_width":3})).await;
    let mcp = &reply["content"][0];
    assert_eq!(mcp["mimeType"], "image/png");
    let png = STANDARD.decode(mcp["data"].as_str().unwrap()).unwrap();
    check_rgb(&png, (3, 2), &rgb);
    let meta = &reply["_meta"]["captures"][0]["image"];
    assert_eq!(meta["at_us"], 123);
    assert_eq!(meta["generation"], generation);
    assert_eq!(meta["width"], 3);
    assert_eq!(meta["height"], 2);

    worker.unwrap().finish(&app.media, Ok(()));
    input_worker.begin_shutdown().await.unwrap();
    drop((router, app));
    crate::log::finish(writer).await.unwrap();

    let dir = crate::tests::run_dir(&root);
    let observations: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["data"]["value"].clone())
        .collect();
    assert_eq!(observations.len(), 3);
    assert_eq!(observations[2]["observation_id"], meta["observation_id"]);
    assert_eq!(fs::read_dir(dir.join("images")).unwrap().count(), 3);
    for (i, event) in observations.iter().enumerate() {
        assert_eq!(event["at_us"], 123);
        assert_eq!(event["generation"], generation);
        assert_eq!(event["width"], 3);
        assert_eq!(event["height"], 2);
        let saved = fs::read(dir.join(event["image"].as_str().unwrap())).unwrap();
        check_rgb(&saved, (3, 2), &rgb);
        if i == 1 {
            assert_eq!(saved, returned[1]);
        }
        if i == 2 {
            assert_eq!(saved, png);
        }
    }
}

#[tokio::test]
async fn mcp_poll_uses_the_latest_frame_even_for_a_completed_request() {
    let (app, r, input_worker) = crate::tests::fixture();
    app.input.connect(crate::input::Target::Mock).await.unwrap();
    let (session, worker) = reserve(&app.media, Kind::Video, "mock");
    session.track.open(Format::Video {
        width: 2,
        height: 1,
        fps: 60.0,
    });
    session.track.push(123, Bytes::from_static(b"123456"));
    let receipt = tool(&r, "dispatch", json!({"commands":[{"replace":{}}]})).await;
    let id = &receipt["structuredContent"]["request_id"];
    let first = tool(&r, "poll", json!({"request_id":id,"wait_us":1000000})).await;
    let report = &first["structuredContent"]["input"];
    assert_eq!(report["status"], "completed", "{first}");
    assert_eq!(report["request_id"], *id);
    let before = &first["_meta"]["captures"][0]["image"];
    assert_eq!(before["at_us"], 123);

    session.track.push(456, Bytes::from_static(b"abcdef"));
    let second = tool(&r, "poll", json!({"request_id":id})).await;
    assert_eq!(second["structuredContent"]["input"], *report);
    let after = &second["_meta"]["captures"][0]["image"];
    assert_eq!(after["at_us"], 456);
    assert_ne!(before["observation_id"], after["observation_id"]);
    for (reply, rgb) in [(&first, b"321654"), (&second, b"cbafed")] {
        let image = reply["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "image")
            .unwrap();
        let png = STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
        check_rgb(&png, (2, 1), rgb);
    }
    worker.unwrap().finish(&app.media, Ok(()));
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn observe_wait_alone_requires_a_frame_newer_than_the_request() {
    let (app, r, input_worker) = crate::tests::fixture();
    let (session, worker) = reserve(&app.media, Kind::Video, "mock");
    session.track.open(Format::Video {
        width: 2,
        height: 1,
        fps: 60.0,
    });
    session.track.push(123, Bytes::from_static(b"123456"));
    let path = "/api/v1/video/observe";
    for args in [
        json!({}),
        json!({"wait_us":0}),
        json!({"after_us":122,"wait_us":1000}),
    ] {
        let http = response(&r, "POST", path, args.to_string(), 200).await;
        assert_eq!(http.headers()["x-iota-at-us"], "123");
        let mcp = tool(&r, "observe", args).await;
        assert_eq!(mcp["_meta"]["captures"][0]["image"]["at_us"], 123);
    }
    for args in [json!({"wait_us":1000}), json!({"after_us":123,"wait_us":0})] {
        let http = request(&r, "POST", path, args.to_string(), 409).await;
        assert_eq!(http["code"], "frame_not_ready");
        let mcp = tool(&r, "observe", args).await;
        assert_eq!(mcp_problem(&mcp), http);
    }

    // 待機開始後に新しいフレームだけを供給する。実際の取得周期には依存しない。
    let mut pending = std::pin::pin!(response(&r, "POST", path, r#"{"wait_us":5000000}"#, 200));
    assert!(futures_util::poll!(&mut pending).is_pending());
    let fresh = now() + 1;
    session.track.push(fresh, Bytes::from_static(b"abcdef"));
    assert_eq!(pending.await.headers()["x-iota-at-us"], fresh.to_string());
    worker.unwrap().finish(&app.media, Ok(()));
    input_worker.begin_shutdown().await.unwrap();
}

fn assert_failed(status: &Value, device: &str, error: &str) {
    assert_eq!(status["status"], "failed");
    assert_eq!(status["device"], device);
    assert_eq!(status["error"], error);
    assert_eq!(status.get("format"), Some(&Value::Null));
}

async fn video_status(r: &Router) -> Value {
    let http = request(r, "POST", "/api/v1/video/status", "{}", 200).await;
    let mcp = tool(r, "status", json!({})).await;
    assert_eq!(mcp["structuredContent"]["video"], http);
    http
}

fn read_logs(root: &tempfile::TempDir) -> (Vec<Value>, Vec<Value>) {
    let dir = crate::tests::run_dir(root);
    assert!(dir.join(".finished").is_file());
    let rows = |file| {
        fs::read_to_string(dir.join(file))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["data"].clone())
            .collect::<Vec<_>>()
    };
    let diagnostics = rows("diagnostics.jsonl");
    let access = if dir.join("access.jsonl").exists() {
        rows("access.jsonl")
    } else {
        vec![]
    };
    (diagnostics, access)
}

#[tokio::test]
async fn connection_is_logged_once_even_when_the_waiter_leaves_before_open() {
    let root = tempfile::tempdir().unwrap();
    let (log, writer) = Log::start(crate::config::Settings {
        path: root.path().to_owned(),
        ..Default::default()
    });
    let media = Media::new(64, 48, 60, 5_000_000, 500_000, Default::default(), log);
    let (session, worker) = reserve(&media, Kind::Video, PONKAN);
    {
        let mut ready = std::pin::pin!(session.track.ready(PONKAN));
        assert!(futures_util::poll!(&mut ready).is_pending());
    }
    session.source.open_ponkan();
    session.source.open_ponkan();
    let (_, shared) = reserve(&media, Kind::Audio, PONKAN);
    assert!(shared.is_none());
    for kind in [Kind::Video, Kind::Audio] {
        assert_eq!(media.status(kind).status, MediaStatus::Connected);
    }
    media.disconnect(Kind::Video).await.unwrap();
    worker.unwrap().finish(&media, Ok(()));
    drop((session, media));
    crate::log::finish(writer).await.unwrap();
    let (rows, _) = read_logs(&root);
    let messages: Vec<_> = rows
        .iter()
        .map(|row| row["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        [
            format!("connect video {PONKAN}"),
            format!("connect audio {PONKAN}"),
            format!("disconnect video {PONKAN}"),
        ]
    );
}

fn configured_sources(
    audio: &str,
) -> (
    crate::App,
    crate::input::InputWorker,
    std::sync::mpsc::Receiver<Sink>,
    std::thread::JoinHandle<()>,
) {
    let config = Config {
        video: Some(PONKAN.into()),
        audio: Some(audio.into()),
        ..Config::default()
    };
    let (media, writer) = test_media();
    let (mut app, input) = server(config, media.log.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    Arc::get_mut(&mut app).unwrap().media.test_workers = Some(tx);
    (app, input, rx, writer)
}

#[tokio::test]
async fn configured_ponkan_failure_requires_an_explicit_retry() {
    let (app, input, workers, writer) = configured_sources(PONKAN);
    let mut startup = Box::pin(crate::connect(&app));
    assert!(futures_util::poll!(&mut startup).is_pending());
    workers
        .try_recv()
        .unwrap()
        .finish(&app.media, Err("USB".into()));
    let result = futures_util::poll!(&mut startup);
    assert!(
        workers.try_recv().is_err(),
        "起動中に同じ機器を再初期化した"
    );
    assert!(result.is_ready());
    drop(startup);
    for kind in [Kind::Video, Kind::Audio] {
        let status = app.media.status(kind);
        assert_eq!(status.status, MediaStatus::Failed);
        assert_eq!(status.error.as_deref(), Some("USB"));
    }
    let mut retry = Box::pin(app.media.connect(Kind::Audio, PONKAN.into()));
    assert!(futures_util::poll!(&mut retry).is_pending());
    let next = workers.try_recv().unwrap();
    next.source.open_ponkan();
    assert_eq!(retry.await.unwrap().status, MediaStatus::Connected);
    assert_eq!(app.media.status(Kind::Video).status, MediaStatus::Failed);
    app.media.connect(Kind::Video, PONKAN.into()).await.unwrap();
    assert!(workers.try_recv().is_err());
    next.finish(&app.media, Ok(()));
    input.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
    drop(app);
    writer.join().unwrap();
}

#[tokio::test]
async fn configured_ponkan_opens_both_tracks_from_one_worker() {
    let (app, input, workers, writer) = configured_sources(PONKAN);
    let mut startup = Box::pin(crate::connect(&app));
    assert!(futures_util::poll!(&mut startup).is_pending());
    let worker = workers.try_recv().unwrap();
    for kind in [Kind::Video, Kind::Audio] {
        assert_eq!(app.media.status(kind).status, MediaStatus::Connecting);
    }
    worker.source.open_ponkan();
    startup.await;
    assert!(workers.try_recv().is_err());
    for kind in [Kind::Video, Kind::Audio] {
        assert_eq!(app.media.status(kind).status, MediaStatus::Connected);
    }
    worker.finish(&app.media, Ok(()));
    input.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
    drop(app);
    writer.join().unwrap();
}

#[tokio::test]
async fn configured_ponkan_timeout_and_shutdown_never_restart_the_worker() {
    for timeout in [false, true] {
        let (app, input, workers, writer) = configured_sources(PONKAN);
        let mut startup = Box::pin(crate::connect(&app));
        assert!(futures_util::poll!(&mut startup).is_pending());
        let worker = workers.try_recv().unwrap();
        if timeout {
            for kind in [Kind::Video, Kind::Audio] {
                let track = app.media.track(kind).unwrap();
                assert!(track.watch_timeout(0, "timeout").await);
                assert_eq!(app.media.status(kind).error.as_deref(), Some("timeout"));
            }
            assert!(futures_util::poll!(&mut startup).is_ready());
        }
        drop(startup);
        let mut shutdown = Box::pin(app.media.shutdown_all());
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(worker.stopped());
        assert!(workers.try_recv().is_err());
        worker.finish(&app.media, Ok(()));
        shutdown.await.unwrap();
        input.begin_shutdown().await.unwrap();
        drop(app);
        writer.join().unwrap();
    }
}

#[tokio::test]
async fn configured_second_device_can_open_after_first_failure() {
    let (app, input, workers, writer) = configured_sources("ponkan:index:8");
    let mut startup = Box::pin(crate::connect(&app));
    assert!(futures_util::poll!(&mut startup).is_pending());
    workers
        .try_recv()
        .unwrap()
        .finish(&app.media, Err("USB".into()));
    assert!(futures_util::poll!(&mut startup).is_pending());
    let audio = workers.try_recv().unwrap();
    audio.source.open_ponkan();
    startup.await;
    assert_eq!(app.media.status(Kind::Video).status, MediaStatus::Failed);
    assert_eq!(app.media.status(Kind::Audio).status, MediaStatus::Connected);
    audio.finish(&app.media, Ok(()));
    input.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
    drop(app);
    writer.join().unwrap();
}

#[tokio::test]
async fn startup_records_a_shared_source_failure_once_and_keeps_preflight_failures() {
    for during_release in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config {
            audio: Some(PONKAN.into()),
            ..Config::default()
        };
        config.log.path = root.path().to_owned();
        let (log, writer) = Log::start(config.log.clone());
        let (app, input_worker) = server(config, log);
        // 映像側に試験用の取得元を先に置く。音声はこれに合流し、実機を開かない。
        let (video, worker) = reserve(&app.media, Kind::Video, PONKAN);
        let worker = worker.unwrap();
        let cause = if during_release {
            video.track.close(None);
            crate::connect(&app).await;
            assert!(app.media.session(Kind::Audio).is_none());
            worker.finish(&app.media, Ok(()));
            releasing().detail
        } else {
            let mut start = Box::pin(crate::connect(&app));
            assert!(futures_util::poll!(&mut start).is_pending());
            let audio = app.media.session(Kind::Audio).unwrap();
            assert!(Arc::ptr_eq(&video.source, &audio.source));
            worker.finish(&app.media, Err("mock startup failure".into()));
            start.await;
            app.media.status(Kind::Audio).error.unwrap()
        };
        input_worker.begin_shutdown().await.unwrap();
        app.media.shutdown_all().await.unwrap();
        drop(app);
        crate::log::finish(writer).await.unwrap();
        let (lines, _) = read_logs(&root);
        let errors: Vec<_> = lines.iter().filter(|l| l["level"] == "error").collect();
        assert_eq!(errors.len(), 1, "{lines:?}");
        assert!(errors[0]["message"].as_str().unwrap().contains(&cause));
    }
}

#[tokio::test]
async fn shutdown_logs_only_successful_disconnects_and_identifies_the_failed_source() {
    let root = tempfile::tempdir().unwrap();
    let (log, writer) = Log::start(crate::config::Settings {
        path: root.path().to_owned(),
        ..Default::default()
    });
    let media = Media::new(32, 24, 60, 5_000_000, 500_000, Default::default(), log);
    let video = pending_video(&media);
    let (_, audio) = reserve(&media, Kind::Audio, "mock");
    let mut shutdown = Box::pin(media.shutdown_all());
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    video.finish(&media, Err("injected release failure".into()));
    audio.unwrap().finish(&media, Ok(()));
    assert!(shutdown.await.is_err());
    drop(media);
    writer.join().unwrap();
    let (lines, _) = read_logs(&root);
    let disconnected: Vec<_> = lines
        .iter()
        .filter(|l| l["level"] == "info")
        .map(|l| l["message"].as_str().unwrap())
        .filter(|msg| msg.starts_with("disconnect "))
        .collect();
    assert_eq!(disconnected, ["disconnect audio mock"]);
    assert!(lines.iter().any(|l| {
        l["level"] == "error"
            && l["message"]
                .as_str()
                .unwrap()
                .contains("video mock: injected release failure")
    }));
}

#[tokio::test]
async fn worker_failure_matches_both_protocols_status_and_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        video: Some("mock".into()),
        mock_width: 32,
        mock_height: 24,
        ..Config::default()
    };
    config.log.path = root.path().to_owned();
    config.log.access = true;
    let (log, writer) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let r = api::router(app.clone());
    let mut errors = Vec::new();
    const FAULT: &str = "mock capture failed / ShutdownObject: 0x80004005";
    for mcp in [false, true] {
        let worker = pending_video(&app.media);
        let track = worker.source.track(Kind::Video).unwrap();
        let mut changed = track.changed.subscribe();
        let before = video_status(&r).await;
        assert_eq!(before["status"], "connected");
        let finish = async {
            changed.changed().await.unwrap();
            assert!(track.closed());
            worker.finish(&app.media, Err(FAULT.into()));
        };
        let (problem, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(disconnect_error(&r, mcp), finish)
        })
        .await
        .unwrap();
        assert_eq!(problem["status"], 503);
        assert_eq!(problem["code"], "device_error");
        assert_eq!(problem["detail"], FAULT);
        errors.push(problem);
        assert_failed(&video_status(&r).await, "mock", FAULT);

        // 新たな世代は実際の mock スレッドで開始。以前の識別子は無効。
        let reply = tool(
            &r,
            "connect_device",
            json!({"kind":"video","device":"mock"}),
        )
        .await;
        let mut current = video_status(&r).await;
        current["kind"] = json!("video");
        assert_eq!(current["status"], "connected");
        assert!(current["error"].is_null());
        assert_eq!(reply["structuredContent"], current);
        let previous = before["format"]["generation"].as_str().unwrap();
        assert_ne!(current["format"]["generation"], previous);
        let stale = request(
            &r,
            "GET",
            &format!("/api/v1/video/stream?generation={previous}"),
            "",
            409,
        )
        .await;
        assert_eq!(stale["code"], "format_changed");
        request(&r, "POST", "/api/v1/video/disconnect", "{}", 200).await;
    }
    assert_eq!(errors[0], errors[1]);
    app.closing.cancel();
    input_worker.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
    drop((app, r));
    crate::log::finish(writer).await.unwrap();
    let (diagnostics, access) = read_logs(&root);
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d["level"] == "error" && d["message"].as_str().unwrap().contains(FAULT))
            .count(),
        2
    );
    for op in ["/api/v1/video/disconnect", "disconnect_device"] {
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| {
                    let msg = d["message"].as_str().unwrap();
                    d["level"] == "warn"
                        && msg.contains(op)
                        && msg.contains("device_error")
                        && msg.contains(FAULT)
                })
                .count(),
            1
        );
    }
    assert_eq!(
        access
            .iter()
            .filter(
                |a| a["value"]["path"] == "/api/v1/video/disconnect" && a["value"]["status"] == 503
            )
            .count(),
        1
    );
    let mcp: Vec<_> = access
        .iter()
        .filter(|a| a["value"]["path"] == "/mcp")
        .collect();
    assert!(!mcp.is_empty() && mcp.iter().all(|a| a["value"]["status"] == 200));
}

#[tokio::test]
async fn release_timeout_survives_late_completion_and_blocks_reopen() {
    let mut config = Config {
        video: Some("mock".into()),
        timeout_us: 1000,
        ..Config::default()
    };
    config.log.level = crate::log::Level::Off;
    let (log, _) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let r = api::router(app.clone());
    let worker = pending_video(&app.media);
    let http = disconnect_error(&r, false).await;
    assert_eq!(http["code"], "release_timeout");
    assert_eq!(http["status"], 503);
    assert_eq!(disconnect_error(&r, true).await, http);
    let mut status = video_status(&r).await;
    assert_eq!(status["status"], "releasing");
    assert_eq!(status["error"], http["detail"]);
    let denied = request(
        &r,
        "POST",
        "/api/v1/video/connect",
        r#"{"device":"mock"}"#,
        409,
    )
    .await;
    assert_eq!(denied["code"], "device_releasing");
    worker.finish(&app.media, Ok(()));
    status["status"] = json!("failed");
    assert_eq!(video_status(&r).await, status);
    let reply = tool(&r, "disconnect_device", json!({"kind":"video"})).await;
    let mut cleared = video_status(&r).await;
    assert_eq!(cleared["status"], "disconnected");
    for key in ["device", "format", "error"] {
        assert_eq!(cleared.get(key), Some(&Value::Null), "{key}");
    }
    cleared["kind"] = json!("video");
    assert_eq!(reply["structuredContent"], cleared);
    input_worker.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
}

async fn stream(r: &Router, kind: &str) -> BodyDataStream {
    response(r, "GET", &format!("/api/v1/{kind}/stream"), "", 200)
        .await
        .into_body()
        .into_data_stream()
}

// 模擬取得元の push または終了が確定した後だけ読む。未通知なら待たずに失敗させる。
fn chunk(body: &mut BodyDataStream) -> Option<Bytes> {
    use futures_util::{FutureExt, StreamExt};
    body.next()
        .now_or_never()
        .expect("配信の更新が未通知")
        .transpose()
        .unwrap()
}

async fn picture(body: &mut BodyDataStream) -> Option<Bytes> {
    use futures_util::StreamExt;
    tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .transpose()
        .unwrap()
}

#[tokio::test]
async fn stalled_reader_loses_only_its_stream_while_input_and_video_continue() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpSocket},
        time::timeout,
    };
    let (app, router, input) = crate::tests::fixture();
    app.input.connect(crate::input::Target::Mock).await.unwrap();
    let (video, worker) = reserve(&app.media, Kind::Video, "mock");
    video.track.encoder.mock_encoder();
    video.track.open(Format::Video {
        width: 1920,
        height: 1080,
        fps: 60.0,
    });
    let frame = Bytes::from(vec![7; 1920 * 1080 * 3]);
    video.track.push(now(), frame.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let local = crate::socket::Local {
        listener,
        limit: Duration::from_millis(150),
        abort_io: tokio_util::sync::CancellationToken::new(),
    };
    let drain = tokio_util::sync::CancellationToken::new();
    let mut http = tokio::spawn(
        axum::serve(local, router.clone())
            .with_graceful_shutdown(drain.clone().cancelled_owned())
            .into_future(),
    );
    let peer = TcpSocket::new_v4().unwrap();
    peer.set_recv_buffer_size(4096).unwrap();
    let mut peer = peer.connect(addr).await.unwrap();
    timeout(Duration::from_secs(5), async {
        peer.write_all(
            format!(
                "GET /api/v1/video/stream HTTP/1.1\r\nHost: {}\r\n\r\n",
                crate::tests::default_host()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut status = [0; 12];
        peer.read_exact(&mut status).await.unwrap();
        assert_eq!(&status, b"HTTP/1.1 200");
        // ここから読み取らない。もう一方は同じルーターから完全なフレームを受け取る。
        let mut joining = Box::pin(stream(&router, "video"));
        assert!(futures_util::poll!(&mut joining).is_pending());
        video.track.push(now(), frame.clone());
        let mut other = joining.await;
        assert_eq!(picture(&mut other).await.unwrap(), "init");
        assert_eq!(picture(&mut other).await.unwrap(), frame);
        let report = request(
            &router,
            "POST",
            "/api/v1/input/act",
            r#"{"commands":[{"patch":{"press":["A"]}}]}"#,
            200,
        )
        .await;
        assert_eq!(report["sent"], 1);
        // 1 枚だけでは送信バッファに収まる場合がある。別の購読者は読み続ける。
        let mut frames = tokio::time::interval(Duration::from_millis(16));
        // 新規受付だけ終了し、唯一の TCP 接続の解放をサーバーの完了で確認する。
        drain.cancel();
        loop {
            tokio::select! {
                result = &mut http => break result.unwrap().unwrap(),
                _ = frames.tick() => {
                    video.track.push(now(), frame.clone());
                    assert_eq!(picture(&mut other).await.unwrap(), frame);
                }
            }
        }
        assert_eq!(video_status(&router).await["status"], "connected");
        video.track.push(now(), frame.clone());
        assert_eq!(picture(&mut other).await.unwrap(), frame);
    })
    .await
    .expect("停滞した接続が解放されないか、他の操作が停止した");
    worker.unwrap().finish(&app.media, Ok(()));
    input.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn shared_source_timeout_then_failure_preserves_input_and_ends_only_affected_streams() {
    let mut config = Config {
        input: Some(crate::input::Target::Mock),
        ..Config::default()
    };
    config.log.level = crate::log::Level::Off;
    let (log, _) = Log::start(config.log.clone());
    let (app, input_worker) = server(config, log);
    let r = api::router(app.clone());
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
    let pending = tool(
        &r,
        "dispatch",
        json!({"commands":[{"offset_us":60_000_000,"patch":{"press":["B"]}}]}),
    )
    .await;
    let id = pending["structuredContent"]["request_id"].as_str().unwrap();
    // reserve だけを使い、Ponkan の列挙・機器接続は行わない。
    let (v, worker) = reserve(&app.media, Kind::Video, PONKAN);
    let (a, second) = reserve(&app.media, Kind::Audio, PONKAN);
    assert!(second.is_none());
    let worker = worker.unwrap();
    v.source.open_ponkan();
    let before = video_status(&r).await;
    v.track.encoder.mock_encoder();
    let mut samples = stream(&r, "audio").await;
    let pixels = Bytes::from(vec![0; 400 * 480 * 3]);
    v.track.push(now(), pixels.clone());
    let mut frames = stream(&r, "video").await;
    assert_eq!(picture(&mut frames).await.unwrap(), "init");
    assert_eq!(picture(&mut frames).await.unwrap(), pixels);
    let mut observation = Box::pin(request(
        &r,
        "POST",
        "/api/v1/video/observe",
        r#"{"after_us":9223372036854775807,"wait_us":5000000}"#,
        409,
    ));
    assert!(futures_util::poll!(&mut observation).is_pending());
    assert!(v.track.watch_timeout(0, "video timeout").await);
    assert_eq!(observation.await["code"], "disconnected");
    assert_eq!(video_status(&r).await["status"], "failed");
    assert_eq!(video_status(&r).await["error"], "video timeout");
    assert!(picture(&mut frames).await.is_none());
    let pcm = Bytes::from_static(&[1, 2, 3, 4]);
    a.track.push(now(), pcm.clone());
    assert_eq!(chunk(&mut samples).unwrap(), pcm);
    let (next, second) = reserve(&app.media, Kind::Video, PONKAN);
    assert!(second.is_none());
    let after = video_status(&r).await;
    assert_eq!(after["status"], "connected");
    assert_ne!(
        before["format"]["generation"],
        after["format"]["generation"]
    );
    let stale = tool(&r, "observe", json!({})).await;
    let problem = mcp_problem(&stale);
    assert_eq!(problem["code"], "no_frame");
    next.track.encoder.mock_encoder();
    let new_pixels = Bytes::from(vec![1; pixels.len()]);
    next.track.push(now(), new_pixels.clone());
    let mut reopened = stream(&r, "video").await;
    assert_eq!(picture(&mut reopened).await.unwrap(), "init");
    assert_eq!(picture(&mut reopened).await.unwrap(), new_pixels);
    worker.finish(&app.media, Err("USB failure".into()));
    assert!(picture(&mut reopened).await.is_none());
    assert!(chunk(&mut samples).is_none());
    let state = tool(&r, "status", json!({})).await;
    let state = &state["structuredContent"];
    for kind in ["video", "audio"] {
        assert_failed(&state[kind], PONKAN, "USB failure");
    }
    assert_eq!(state["input"]["state"]["buttons"], json!(["A"]));
    assert_eq!(state["input"]["pending_commands"], 1);
    let key = json!({"request_id":id}).to_string();
    let report = request(&r, "POST", "/api/v1/input/poll", key.clone(), 200).await;
    assert_eq!(report["status"], "pending");
    assert_eq!(
        request(&r, "POST", "/api/v1/input/cancel", key, 200).await["sent"],
        0
    );
    input_worker.begin_shutdown().await.unwrap();
    app.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn unavailable_encoder_only_fails_the_stream() {
    let (app, router, input) = crate::tests::fixture();
    let (v, worker) = reserve(&app.media, Kind::Video, "mock");
    v.track.encoder.fail_encoder();
    v.track.open(Format::Video {
        width: 2,
        height: 2,
        fps: 60.0,
    });
    v.track.push(now(), Bytes::from_static(&[17; 12]));
    let problem = request(&router, "GET", "/api/v1/video/stream", "", 503).await;
    assert_eq!(problem["code"], "device_error");
    let shot = response(
        &router,
        "POST",
        "/api/v1/video/observe",
        r#"{"format":"raw"}"#,
        200,
    )
    .await;
    assert_eq!(
        &axum::body::to_bytes(shot.into_body(), 12).await.unwrap()[..],
        &[17; 12]
    );
    worker.unwrap().finish(&app.media, Ok(()));
    input.begin_shutdown().await.unwrap();
}
