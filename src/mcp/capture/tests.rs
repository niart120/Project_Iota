use super::*;

async fn mock() -> (App, input::InputWorker) {
    let (s, _, input_worker) = crate::tests::fixture();
    crate::connect(&s).await;
    s.media.snapshot(Some(0), 1_000_000).await.unwrap();
    (s, input_worker)
}

#[tokio::test]
async fn failed_task_only_loses_its_own_slot() {
    let (s, input_worker) = mock().await;
    let args = json!({
        "start_us":0, "commands":[{"patch":{"press":["A"]},"hold_us":3}],
        "capture_offsets_us":[0,1,2]
    });
    let sequence = input::Request::parse(&args, true, s.c.max_commands).unwrap();
    let offsets = sequence.offsets().to_vec();
    let (receipt, rx) = s.input.submit(sequence).await.unwrap();
    let result = rx.await.unwrap();
    let dims = Observe::default();
    let first = s.snapshot(dims, Some(receipt.request_id)).await;
    let third = s.snapshot(dims, Some(receipt.request_id)).await;
    let (ready, wait) = oneshot::channel();
    let mut pending = JoinQueue::new();
    pending.spawn(async move {
        wait.await.unwrap();
        image(first).await
    });
    pending.spawn(async { panic!("injected conversion failure") });
    pending.spawn(async move {
        let shot = image(third).await;
        ready.send(()).unwrap();
        shot
    });
    let reply = finish_action(&s, result, dims, offsets, pending).await;
    let v = json!(reply);
    let summary = &v["structuredContent"];
    assert_eq!(v["isError"], false);
    assert_eq!(summary["input"]["status"], "completed");
    assert_eq!(summary["input"]["sent"], 2);
    assert_eq!(summary["captures"][1]["slot"], 1);
    assert_eq!(summary["captures"][1]["error"]["code"], "internal");
    assert_eq!(v["content"].as_array().unwrap().len(), 7);
    let meta = v["_meta"]["captures"].as_array().unwrap();
    assert_eq!(meta.len(), 3);
    for (i, slot) in [json!(0), json!(2), json!("final")].into_iter().enumerate() {
        assert_eq!(meta[i]["slot"], slot);
        let label = v["content"][1 + 2 * i]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(label).unwrap()["capture"],
            slot
        );
        assert_eq!(v["content"][2 + 2 * i]["type"], "image");
    }
    assert!(meta.windows(2).all(|pair| {
        let id = |m: &Value| m["image"]["observation_id"].as_u64().unwrap();
        id(&pair[0]) < id(&pair[1])
    }));
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn normal_completion_before_capture_keeps_every_overdue_slot() {
    let (s, input_worker) = mock().await;
    let args = json!({
        "start_us":0, "commands":[{"offset_us":2,"replace":{}}],
        "capture_offsets_us":[0,1]
    });
    let sequence = input::Request::parse(&args, true, s.c.max_commands).unwrap();
    let offsets = sequence.offsets().to_vec();
    let (receipt, rx) = s.input.submit(sequence).await.unwrap();
    // 送信後に受け付けた停止で、確定済みの正常完了は上書きされない。
    assert_eq!(s.input.stop().await.unwrap().cancelled, 0);
    let reply = scheduled(&s, Observe::default(), offsets, receipt, rx)
        .await
        .unwrap();
    let summary = reply.structured_content.unwrap();
    assert_eq!(summary["input"]["status"], "completed");
    assert_eq!(
        summary["captures"],
        json!([
            {"slot":0,"ok":true}, {"slot":1,"ok":true}, {"slot":"final","ok":true}
        ])
    );
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn stop_before_capture_skips_overdue_slots_but_keeps_final() {
    let (s, input_worker) = mock().await;
    // 撮影予定を過去、最初の命令を遠い未来に置き、停止完了後に撮影側を動かす。
    let args = json!({
        "start_us":0, "commands":[{"offset_us":i64::MAX,"patch":{"press":["A"]}}],
        "capture_offsets_us":[0,1]
    });
    let sequence = input::Request::parse(&args, true, s.c.max_commands).unwrap();
    let offsets = sequence.offsets().to_vec();
    let (receipt, rx) = s.input.submit(sequence).await.unwrap();
    assert_eq!(s.input.stop().await.unwrap().cancelled, 1);
    let reply = scheduled(&s, Observe::default(), offsets, receipt, rx)
        .await
        .unwrap();
    let v = json!(reply);
    let summary = &v["structuredContent"];
    assert_eq!(summary["input"]["status"], "cancelled");
    assert_eq!(summary["input"]["reason"]["code"], "stop");
    assert_eq!(summary["input"]["sent"], 0);
    for i in 0..2 {
        let slot = &summary["captures"][i];
        assert_eq!(slot["slot"], i);
        assert_eq!(slot["error"]["code"], "capture_skipped", "{summary}");
        assert_eq!(slot["error"]["status"], 409);
        assert_eq!(slot["error"]["type"], "urn:iota:capture_skipped");
    }
    assert_eq!(summary["captures"][2], json!({"slot":"final","ok":true}));
    assert_eq!(v["_meta"]["captures"].as_array().unwrap().len(), 1);
    assert_eq!(v["_meta"]["captures"][0]["slot"], "final");
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn video_disconnect_or_reconnect_does_not_replace_an_earlier_shot() {
    for reconnect in [false, true] {
        let (s, input_worker) = mock().await;
        let (original, _) = s.media.snapshot(None, 0).await.unwrap();
        let args = json!({
            "start_us":0, "commands":[{"patch":{"press":["A"]},"hold_us":i64::MAX}],
            "capture_offsets_us":[0,i64::MAX-1]
        });
        let sequence = input::Request::parse(&args, true, s.c.max_commands).unwrap();
        let offsets = sequence.offsets().to_vec();
        let (receipt, rx) = s.input.submit(sequence).await.unwrap();
        let mut action = std::pin::pin!(scheduled(&s, Observe::default(), offsets, receipt, rx));
        assert!(futures_util::poll!(&mut action).is_pending());
        s.media.disconnect(media::Kind::Video).await.unwrap();
        if reconnect {
            s.media
                .connect(media::Kind::Video, "mock".into())
                .await
                .unwrap();
            s.media.snapshot(Some(0), 1_000_000).await.unwrap();
        }
        assert_eq!(s.input.stop().await.unwrap().cancelled, 1);
        let reply = tokio::time::timeout(Duration::from_secs(2), action)
            .await
            .unwrap()
            .unwrap();
        let v = json!(reply);
        let images = v["_meta"]["captures"].as_array().unwrap();
        assert_eq!(images[0]["slot"], 0);
        assert_eq!(images[0]["image"]["generation"], ids::generation(original));
        if reconnect {
            let (current, _) = s.media.snapshot(None, 0).await.unwrap();
            assert_ne!(original, current);
            assert_eq!(images[1]["slot"], "final");
            assert_eq!(images[1]["image"]["generation"], ids::generation(current));
        } else {
            assert_eq!(images.len(), 1);
            let last = &v["structuredContent"]["captures"][2];
            assert_eq!(last["slot"], "final");
            assert_eq!(last["error"]["code"], "disconnected");
        }
        input_worker.begin_shutdown().await.unwrap();
        s.media.shutdown_all().await.unwrap();
    }
}

#[tokio::test]
async fn cancel_without_missing_frames_still_warns_about_partial_input() {
    let (s, worker) = mock().await;
    let args = json!({"start_us":0,"commands":[{"patch":{"press":["L"]},"hold_us":i64::MAX}]});
    let seq = input::Request::parse(&args, true, s.c.max_commands).unwrap();
    let (receipt, rx) = s.input.submit(seq).await.unwrap();
    assert_eq!(
        json!(s.input.status().await.unwrap())["pending_commands"],
        1
    );
    s.input.cancel_all().await.unwrap();
    let v = json!(
        scheduled(&s, Observe::default(), vec![], receipt, rx)
            .await
            .unwrap()
    );
    assert_eq!(v["isError"], false);
    let summary = &v["structuredContent"];
    assert_eq!(summary["captures"][0]["ok"], true);
    assert_eq!(summary["input"]["sent"], 1);
    assert!(summary["notice"].is_string());
    assert_eq!(v["_meta"]["start_us"], 0);
    assert!(v["_meta"]["request_id"].is_string());
    worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn cancel_all_during_wait_preserves_captured_image_and_partial_input() {
    let (s, input_worker) = mock().await;
    let args = json!({
        "start_us":0, "commands":[{"patch":{"press":["A"]},"hold_us":i64::MAX}],
        "capture_offsets_us":[0,i64::MAX-1]
    });
    let sequence = input::Request::parse(&args, true, s.c.max_commands).unwrap();
    let offsets = sequence.offsets().to_vec();
    let (receipt, rx) = s.input.submit(sequence).await.unwrap();
    let mut action = std::pin::pin!(scheduled(&s, Observe::default(), offsets, receipt, rx));
    assert!(futures_util::poll!(&mut action).is_pending());
    assert_eq!(s.input.cancel_all().await.unwrap().cancelled, 1);
    let reply = tokio::time::timeout(Duration::from_secs(2), action)
        .await
        .unwrap()
        .unwrap();
    let v = json!(reply);
    let summary = &v["structuredContent"];
    assert_eq!(summary["input"]["sent"], 1);
    assert_eq!(summary["input"]["reason"]["code"], "cancel_all");
    assert!(summary["input"].get("request_id").is_none());
    assert!(summary["input"].get("sent_us").is_none());
    assert_eq!(v["_meta"]["sent_us"].as_array().unwrap().len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(v["content"][0]["text"].as_str().unwrap()).unwrap(),
        *summary
    );
    assert_eq!(summary["captures"][1]["error"]["code"], "capture_skipped");
    assert_eq!(v["_meta"]["captures"][0]["slot"], 0);
    assert_eq!(v["_meta"]["captures"][1]["slot"], "final");
    assert_eq!(v["isError"], false);
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}
