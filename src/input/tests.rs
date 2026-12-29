use super::*;
use crate::config::Settings;
use serde_json::{Value, json};
use std::{sync::mpsc, time::Duration};

fn silent() -> Arc<Log> {
    Log::start(Settings {
        level: crate::log::Level::Off,
        ..Settings::default()
    })
    .0
}
fn mock() -> Scheduler {
    let mut s = Scheduler::new(8, 2, silent());
    s.connect(&Target::Mock).unwrap();
    s
}
fn dispatch(s: &mut Scheduler, v: Value) -> u64 {
    let request = Request::parse(&v, false, 8).unwrap();
    s.schedule(request.prepare(8).unwrap(), None)
        .unwrap()
        .request_id
}

#[test]
fn records_only_accepted_arguments_and_the_state_at_each_send_attempt() {
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let (log, writer) = Log::start(Settings {
        path: root.path().to_owned(),
        level: crate::log::Level::Error,
        request: true,
        execution: true,
        ..Settings::default()
    });
    let mut s = Scheduler::new(8, 2, log);
    s.connect(&Target::Mock).unwrap();
    let rejected = Request::parse(
        &json!({"commands":[{"patch":{"press":["A"]}},{"offset_us":i64::MAX,"replace":{}}]}),
        false,
        8,
    )
    .unwrap();
    assert!(s.schedule(rejected.prepare(8).unwrap(), None).is_err());
    assert_eq!(s.status().pending_commands, 0);
    assert!(s.live.is_empty());
    let args = json!({"capture_offsets_us":[0], "commands":[
        {"patch":{"press":["A"],"release":["B"],"touch":[]},"hold_us":10},
        {"offset_us":20,"patch":{"press":["X"]}}
    ]});
    let request = Request::parse(&args, true, 8).unwrap();
    let receipt = s.schedule(request.prepare(8).unwrap(), None).unwrap();
    s.send_next();
    s.send_next();
    s.device.as_mut().unwrap().fail = true;
    s.send_next();
    let report = s.result(receipt.request_id).unwrap().borrow().clone();
    drop(s);
    writer.join().unwrap();
    let dir = crate::tests::run_dir(&root);
    // 送信と復帰がともに失敗しても、診断には切断の原因が一度だけ残る。
    let diagnostic: Value =
        serde_json::from_slice(&fs::read(dir.join("diagnostics.jsonl")).unwrap()).unwrap();
    assert_eq!(diagnostic["data"]["level"], "error");
    assert!(
        diagnostic["data"]["message"]
            .as_str()
            .unwrap()
            .contains(&report.reason.as_ref().unwrap().detail)
    );
    let events: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["data"].take())
        .collect();
    let [connect, accepted, down, up, failed, recovery] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(connect["value"]["reason"], "connect");
    let id = crate::ids::request(receipt.request_id);
    assert_eq!(
        accepted,
        &json!({"kind":"request","value":{
            "request_id":id, "args":args, "device":"mock",
            "accepted_us":receipt.start_us, "start_us":receipt.start_us
        }})
    );
    for (i, event) in [down, up, failed].into_iter().enumerate() {
        assert_eq!(event["kind"], "execution");
        let v = &event["value"];
        assert_eq!(v["request_id"], id);
        assert_eq!(v["index"], i);
        assert_eq!(v["scheduled_us"], receipt.start_us + 10 * i as i64);
        if i < 2 {
            assert_eq!(v["sent_us"], report.sent_us[i]);
            assert_eq!(v.get("error"), Some(&Value::Null));
        }
    }
    assert_eq!(down["value"]["state"]["buttons"], json!(["A"]));
    assert_eq!(up["value"]["state"]["buttons"], json!([]));
    assert_eq!(failed["value"]["state"]["buttons"], json!(["X"]));
    assert!(failed["value"]["error"].is_string());
    assert_eq!(recovery["value"]["reason"], "recovery");
    assert!(recovery["value"]["error"].is_string());
    assert!(recovery["value"].get("request_id").is_none());
    assert_eq!(recovery["value"]["state"]["buttons"], json!([]));
}

#[test]
fn oversized_array_is_rejected_before_decoding_rows() {
    let oversized = json!({"commands":[{"patch":{"dpad":false}},{"replace":{}}]});
    let err = Request::parse(&oversized, false, 1).err().unwrap();
    assert_eq!(err.code, crate::Code::CommandLimitExceeded);
    assert_eq!(err.pointer.as_deref(), Some("/commands"));
}

#[test]
fn invalid_sequence_is_rejected_before_scheduling() {
    for args in [
        json!([null,null,[{"replace":{}}],[]]),
        json!({"commands":[[0,null,true,{},null,null,null,null]]}),
        json!({"commands":[]}),
        json!({"commands":[{}]}),
        json!({"commands":[{"patch":{"right":[0]}}]}),
        json!({"commands":[{"patch":{"touch":[320,0]}}]}),
        json!({"commands":[{"patch":{"dpad":"UP_DOWN"}}]}),
        json!({"commands":[{"patch":{"dpad":"UP"},"hold_us":0}]}),
        json!({"commands":[{"replace":{}}],"delay_us":2}),
        json!({"commands":[{"replace":{}}],"at_us":1}),
        json!({"commands":[{"replace":{}}],"start_us":-1}),
        json!({"commands":[{"replace":{}}],"capture_offsets_us":[]}),
        json!({"commands":[{"replace":{}}],"unexpected":true}),
    ] {
        assert!(
            Request::parse(&args, false, 8)
                .and_then(|r| r.prepare(8))
                .is_err(),
            "{args}"
        );
    }
}

#[test]
fn unsupported_second_row_rejects_the_whole_plan() {
    for (family, unsupported) in [
        (Protocol::ThreeDs, json!({"patch":{"release":["PLUS"]}})),
        (Protocol::PokeCon, json!({"patch":{"touch":[]}})),
        (Protocol::Ch552, json!({"patch":{"press":["START"]}})),
    ] {
        let v = json!({"commands":[{"patch":{"press":["A"]}},unsupported]});
        let result = Request::parse(&v, false, 8)
            .unwrap()
            .prepare(2)
            .unwrap()
            .plan(1, family, 2);
        assert!(matches!(result, Err(e) if e.code == crate::Code::UnsupportedInput));
    }
}

#[test]
fn input_errors_point_to_the_offending_value_before_expansion() {
    for (bad, path) in [
        (
            json!({"patch":{"left":[101,0]}}),
            "/commands/1/patch/left/0",
        ),
        (
            json!({"patch":{"right":[0,"x"]}}),
            "/commands/1/patch/right/1",
        ),
        (
            json!({"patch":{"touch":[0,240]}}),
            "/commands/1/patch/touch/1",
        ),
        (json!({"hold_us":null}), "/commands/1/hold_us"),
        (
            json!({"patch":{"press":["X/~"]}}),
            "/commands/1/patch/press/0",
        ),
        (json!({"patch":{"press":[""]}}), "/commands/1/patch/press/0"),
        (json!({"patch":{"press":[42]}}), "/commands/1/patch/press/0"),
        (
            json!({"patch":{"dpad":{"CENTER":null}}}),
            "/commands/1/patch/dpad",
        ),
        (
            json!({"offset_us":-1,"replace":{}}),
            "/commands/1/offset_us",
        ),
    ] {
        let args = json!({"commands":[{"patch":{"press":["B"]},"hold_us":5},bad]});
        let err = Request::parse(&args, false, 8)
            .and_then(|v| v.prepare(8))
            .err()
            .unwrap();
        assert_eq!(err.code, crate::Code::InvalidArgument);
        assert_eq!(err.pointer.as_deref(), Some(path), "{args}");
    }
}
#[test]
fn expansion_validates_capacity_and_capture_deadlines() {
    let mut args =
        json!({"commands":[{"patch":{"press":["A"]},"hold_us":10}],"capture_offsets_us":[0,9]});
    let plan = |v: &Value, max, free| {
        Request::parse(v, true, max)?
            .prepare(max)?
            .plan(15, Protocol::Mock, free)
    };
    assert!(plan(&args, 1, 2).is_err());
    assert!(matches!(plan(&args,2,1),Err(e) if e.code==crate::Code::QueueFull));
    let p = plan(&args, 2, 2).unwrap();
    assert_eq!((p.start, p.actions[0].0, p.actions[1].0), (15, 15, 25));
    for bad in [json!([10]), json!([9, 1]), json!([1, 1]), json!([-1])] {
        args["capture_offsets_us"] = bad;
        assert!(plan(&args, 2, 2).is_err());
    }
}
#[test]
fn ties_preserve_expansion_and_receipt_order_without_coalescing() {
    let mut s = mock();
    let first = dispatch(
        &mut s,
        json!({"start_us":0,"commands":[
        {"replace":{"buttons":["A"]},"hold_us":1},
        {"patch":{"press":["A"]},"offset_us":1}]}),
    );
    let second = dispatch(
        &mut s,
        json!({"start_us":1,"commands":[{"patch":{"press":["B"]}}]}),
    );
    for buttons in [json!(["A"]), json!([]), json!(["A"]), json!(["A", "B"])] {
        s.send_next();
        assert_eq!(json!(s.status().state.unwrap().buttons), buttons);
    }
    assert_eq!(s.result(first).unwrap().borrow().sent, 3);
    assert_eq!(s.result(second).unwrap().borrow().sent, 1);
}
#[test]
fn timed_release_changes_only_specified_controls_even_after_overwrite() {
    let mut s = mock();
    dispatch(
        &mut s,
        json!({"start_us":0,"commands":[{"patch":{"press":["A"]},"hold_us":5}]}),
    );
    dispatch(
        &mut s,
        json!({"start_us":2,"commands":[
        {"patch":{"release":["A"]}},{"patch":{"press":["A","B"]},"offset_us":1}]}),
    );
    while !s.queue.is_empty() {
        s.send_next();
    }
    assert_eq!(json!(s.status().state.unwrap().buttons), json!(["B"]));
}
#[test]
fn cancelling_one_running_request_preserves_the_other_release() {
    let mut s = mock();
    let a = dispatch(
        &mut s,
        json!({"start_us":0,"commands":[{"patch":{"press":["A"]},"hold_us":5}]}),
    );
    let b = dispatch(
        &mut s,
        json!({"start_us":1,"commands":[{"patch":{"press":["B"]},"hold_us":2}]}),
    );
    let progress = s.result(b).unwrap();
    assert_eq!(progress.borrow().status, Status::Pending);
    s.send_next();
    s.send_next();
    {
        let r = progress.borrow();
        assert_eq!((r.status, r.sent, r.total), (Status::Running, 1, 2));
        assert_eq!(r.sent_us.len(), 1);
    }
    let cancelled = s.cancel(a).unwrap();
    assert_eq!(cancelled.borrow().status, Status::Cancelled);
    assert_eq!(cancelled.borrow().sent, 1);
    assert_eq!(s.status().pending_commands, 1);
    assert_eq!(json!(s.status().state.unwrap().buttons), json!(["A", "B"]));
    s.send_next();
    let r = progress.borrow();
    assert_eq!(
        (r.status, r.sent, r.sent_us.len()),
        (Status::Completed, 2, 2)
    );
    assert_eq!(json!(s.status().state.unwrap().buttons), json!(["A"]));
    assert_eq!(s.status().pending_commands, 0);
}

#[test]
fn history_evicts_by_completion_order_and_existing_waiters_keep_the_result() {
    // 履歴は2件。受付 A,B,C に対し B,C,A の順に完了する。
    let mut s = mock();
    let a = dispatch(&mut s, json!({"start_us":4,"commands":[{"replace":{}}]}));
    let b = dispatch(&mut s, json!({"start_us":1,"commands":[{"replace":{}}]}));
    let c = dispatch(&mut s, json!({"start_us":3,"commands":[{"replace":{}}]}));
    let waiter = s.result(b).unwrap();
    let cancelled = s.cancel(b).unwrap();
    assert_eq!(*cancelled.borrow(), *s.cancel(b).unwrap().borrow());
    s.send_next();
    assert_eq!(s.result(b).unwrap().borrow().status, Status::Cancelled);
    s.send_next();
    assert!(s.result(b).is_err());
    assert_eq!(*waiter.borrow(), *cancelled.borrow());
    assert_eq!(s.result(c).unwrap().borrow().status, Status::Completed);
    assert_eq!(s.result(a).unwrap().borrow().status, Status::Completed);
}

#[test]
fn write_failure_fails_running_jobs_cancels_pending_and_drops_state() {
    let mut s = mock();
    s.history = 3;
    let running = dispatch(
        &mut s,
        json!({"start_us":0,"commands":[{"patch":{"press":["B"]},"hold_us":3}]}),
    );
    let failed = dispatch(
        &mut s,
        json!({"start_us":1,"commands":[{"patch":{"press":["A"]}}]}),
    );
    let pending = dispatch(&mut s, json!({"start_us":2,"commands":[{"replace":{}}]}));
    s.send_next();
    s.device.as_mut().unwrap().fail = true;
    s.send_next();
    for (id, status, sent) in [
        (running, "failed", 1),
        (failed, "failed", 0),
        (pending, "cancelled", 0),
    ] {
        let result = json!(*s.result(id).unwrap().borrow());
        assert_eq!(result["status"], status);
        assert_eq!(result["sent"], sent);
        assert_eq!(result["sent_us"].as_array().unwrap().len(), sent as usize);
        assert_eq!(result["reason"]["code"], "write_failed");
        assert!(result.get("error").is_none());
    }
    assert!(s.status().state.is_none() && s.error.is_some() && s.queue.is_empty());
    s.connect(&Target::Mock).unwrap();
    assert_eq!(json!(s.status().state.unwrap().buttons), json!([]));
}
#[test]
fn passive_device_loss_cancels_the_rest_of_a_running_request() {
    let mut s = mock();
    let status = json!(s.status());
    assert_eq!(status["status"], "connected");
    assert_eq!(status["target"], json!({"device":"mock"}));
    assert_eq!(
        status["capabilities"]["touch"],
        json!({"width":320,"height":240})
    );
    let id = dispatch(
        &mut s,
        json!({"start_us":0,"commands":[{"patch":{"press":["A"]},"hold_us":20}]}),
    );
    s.send_next();
    s.fault(Reason::new(ReasonCode::DeviceLost, "port removed"));
    let result = s.result(id).unwrap();
    let report = result.borrow();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(report.sent, 1);
    assert_eq!(json!(report.reason.as_ref().unwrap().code), "device_lost");
    assert!(s.status().status == InputConnection::Failed && s.status().capabilities.is_none());
    let cleared = s.disconnect().unwrap();
    assert_eq!(cleared.status, InputConnection::Disconnected);
    assert!(cleared.error.is_none());
}

#[tokio::test]
async fn polling_a_failed_input_is_a_successful_query() {
    let (s, router, input_worker) = crate::tests::fixture();
    crate::connect(&s).await;
    s.input
        .execute(|scheduler| {
            scheduler.device.as_mut().unwrap().fail = true;
            Ok(())
        })
        .await
        .unwrap();
    let job = crate::tests::tool(&router, "dispatch", json!({"commands":[{"replace":{}}]})).await;
    let id = &job["structuredContent"]["request_id"];
    let reply = crate::tests::tool(
        &router,
        "poll",
        json!({"request_id":id,"wait_us":1_000_000}),
    )
    .await;
    assert_eq!(reply["isError"], false);
    let report = &reply["structuredContent"]["input"];
    assert_eq!(&report["request_id"], id);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["reason"]["code"], "write_failed");
    assert_eq!(report["sent"], 0);
    assert_eq!(reply["_meta"]["sent_us"], json!([]));
    assert_eq!(reply["_meta"]["instance_id"], crate::ids::instance());
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn mcp_write_failure_skips_future_slots_and_still_captures_final() {
    let (s, router, input_worker) = crate::tests::fixture();
    crate::connect(&s).await;
    s.media.snapshot(Some(0), 1_000_000).await.unwrap();
    s.input
        .execute(|scheduler| {
            scheduler.device.as_mut().unwrap().fail = true;
            Ok(())
        })
        .await
        .unwrap();
    let args = json!({
        "commands":[{"patch":{"press":["A"]},"hold_us":60_000_000}],
        "capture_offsets_us":[30_000_000]
    });
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        crate::tests::tool(&router, "act_and_observe", args),
    )
    .await
    .unwrap();
    let summary = &reply["structuredContent"];
    assert_eq!(reply["isError"], true);
    assert_eq!(summary["input"]["status"], "failed");
    assert_eq!(reply["_meta"]["instance_id"], crate::ids::instance());
    assert_eq!(summary["input"]["reason"]["code"], "write_failed");
    assert!(summary["input"].get("request_id").is_none());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(reply["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        *summary
    );
    assert_eq!(summary["input"]["sent"], 0);
    assert_eq!(summary["captures"][0]["error"]["code"], "capture_skipped");
    assert_eq!(summary["captures"][1], json!({"slot":"final","ok":true}));
    assert_eq!(reply["_meta"]["captures"][0]["slot"], "final");
    assert!(
        reply["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["type"] == "image")
    );
    input_worker.begin_shutdown().await.unwrap();
    s.media.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn earlier_request_runs_while_a_distant_reservation_is_pending() {
    let (input, input_worker) = Input::start(2, 2, 2, silent());
    input.connect(Target::Mock).await.unwrap();
    let far = json!({"start_us":i64::MAX,"commands":[{"replace":{}}]});
    let pending = input
        .dispatch(Request::parse(&far, false, 8).unwrap())
        .await
        .unwrap();
    let near = json!({"commands":[{"offset_us":5000,"patch":{"press":["A"]}}]});
    let receipt = input
        .dispatch(Request::parse(&near, false, 8).unwrap())
        .await
        .unwrap();
    let report = input.poll(receipt.request_id, 1_000_000).await.unwrap();
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.sent, 1);
    assert!(report.sent_us[0] >= receipt.start_us + 5000);
    assert_eq!(input.cancel(pending.request_id).await.unwrap().sent, 0);
    let status = input.status().await.unwrap();
    assert_eq!(status.pending_commands, 0);
    assert!(status.state.unwrap().buttons.contains("A"));
    input_worker.begin_shutdown().await.unwrap();
}

// 入力スレッドを登録直後で止め、期限到来済みの押下・解除と別要求を競合させる。
async fn block_after_scheduling(input: &Input) -> (mpsc::Sender<()>, oneshot::Receiver<Report>) {
    let (entered, blocked) = oneshot::channel();
    let (resume, wait) = mpsc::channel();
    let (reply, report) = oneshot::channel();
    let args = json!({"start_us":0,"commands":[{"patch":{"press":["A"]},"hold_us":1}]});
    let request = Request::parse(&args, false, 8).unwrap().prepare(2).unwrap();
    let mut schedule = std::pin::pin!(input.execute(move |s| {
        s.schedule(request, Some(reply)).unwrap();
        entered.send(()).unwrap();
        wait.recv().unwrap();
        Ok(())
    }));
    assert!(futures_util::poll!(&mut schedule).is_pending());
    blocked.await.unwrap();
    (resume, report)
}

#[tokio::test]
async fn stop_interrupts_a_backlog_after_one_due_command() {
    let (input, input_worker) = Input::start(2, 2, 1, silent());
    input.connect(Target::Mock).await.unwrap();
    let (resume, report) = block_after_scheduling(&input).await;
    let mut stop = std::pin::pin!(input.stop());
    assert!(futures_util::poll!(&mut stop).is_pending());
    resume.send(()).unwrap();
    assert_eq!(stop.await.unwrap().cancelled, 1);
    let report = report.await.unwrap();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(report.sent, 1);
    assert_eq!(json!(report.reason.unwrap().code), "stop");
    assert!(
        input
            .status()
            .await
            .unwrap()
            .state
            .unwrap()
            .buttons
            .is_empty()
    );
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_preempts_queued_operations_and_due_commands() {
    let (input, input_worker) = Input::start(2, 2, 1, silent());
    input.connect(Target::Mock).await.unwrap();
    let (resume, report) = block_after_scheduling(&input).await;
    let mut queued = std::pin::pin!(input.status());
    assert!(futures_util::poll!(&mut queued).is_pending());
    let exit = input_worker.begin_shutdown();
    // 入力スレッドは処理中で、終了結果もまだ poll していない。
    assert!(matches!(
        futures_util::poll!(std::pin::pin!(input.status())),
        std::task::Poll::Ready(Err(e)) if e.code == crate::Code::ShuttingDown
    ));
    resume.send(()).unwrap();
    let stopped = exit.await.unwrap();
    let report = report.await.unwrap();
    assert_eq!(report.sent, 0);
    assert_eq!(json!(report.reason.unwrap().code), "shutdown");
    assert_eq!(stopped.cancelled, 1);
    assert!(matches!(queued.await, Err(e) if e.code == crate::Code::ShuttingDown));
}

#[tokio::test]
async fn dropping_shutdown_waiter_still_wakes_and_cancels_distant_reservation() {
    let (input, input_worker) = Input::start(1, 1, 1, silent());
    input.connect(Target::Mock).await.unwrap();
    let args = json!({"start_us":i64::MAX,"commands":[{"patch":{"press":["A"]}}]});
    let (_, report) = input
        .submit(Request::parse(&args, false, 8).unwrap())
        .await
        .unwrap();

    drop(input_worker.begin_shutdown());
    // チャネル切断を点検する 1 秒周期や次の予約時刻を待たずに起きる。
    let report = tokio::time::timeout(Duration::from_millis(500), report)
        .await
        .expect("input did not wake")
        .unwrap();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(json!(report.reason.unwrap().code), "shutdown");
    assert_eq!(report.sent, 0);
}

#[tokio::test]
async fn shutdown_reports_failed_neutral_and_resolves_waiting_input() {
    let (input, input_worker) = Input::start(1, 1, 1, silent());
    input.connect(Target::Mock).await.unwrap();
    let args = json!({"start_us":i64::MAX,"commands":[{"replace":{}}]});
    let (_, report) = input
        .submit(Request::parse(&args, false, 8).unwrap())
        .await
        .unwrap();
    input
        .execute(|s| {
            s.device.as_mut().unwrap().fail = true;
            Ok(())
        })
        .await
        .unwrap();

    assert!(
        matches!(input_worker.begin_shutdown().await, Err(e) if e.code == crate::Code::DeviceError)
    );
    let report = report.await.unwrap();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(json!(report.reason.unwrap().code), "write_failed");
    assert_eq!(report.sent, 0);
}

#[tokio::test]
async fn shutdown_resolves_sync_requests_with_a_distinct_reason() {
    let (client, input_worker) = Input::start(2, 2, 1, silent());
    client.connect(Target::Mock).await.unwrap();
    let delayed = json!({"start_us":i64::MAX,"commands":[{"replace":{}}]});
    let (_, done) = client
        .submit(Request::parse(&delayed, false, 8).unwrap())
        .await
        .unwrap();
    assert_eq!(input_worker.begin_shutdown().await.unwrap().cancelled, 1);
    let report = done.await.unwrap();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(json!(report.reason.unwrap().code), "shutdown");
    assert_eq!(report.sent, 0);
}

#[test]
fn recording_keeps_explicit_defaults_and_omissions() {
    let args = json!({
        "start_us": 0,
        "commands": [
            {"offset_us": 0, "patch":{"press": [], "touch": []}},
            {"replace":{}},
            {"patch":{"press":["A"]}, "hold_us": 20}
        ],
        "capture_offsets_us": []
    });
    assert_eq!(json!(Request::parse(&args, true, 8).unwrap()), args);
}

#[tokio::test]
async fn poll_and_sync_do_not_lock_scheduler_or_share_history() {
    let (client, input_worker) = Input::start(2, 2, 1, silent());
    client.connect(Target::Mock).await.unwrap();
    let at = now() + 20_000;
    let args = json!({"start_us":at,"commands":[{"patch":{"press":["A"]},"hold_us":2000}]});
    let r = client
        .dispatch(Request::parse(&args, false, 8).unwrap())
        .await
        .unwrap();
    let report = client.poll(r.request_id, 1_000_000).await.unwrap();
    assert_eq!(report.status, Status::Completed);
    assert_eq!(json!(r)["request_id"], crate::ids::request(r.request_id));
    assert_eq!(json!(report)["request_id"], json!(r)["request_id"]);
    assert!(report.reason.is_none());
    assert!(report.sent_us[0] >= at);
    assert!(report.sent_us[1] >= at + 2000);
    let neutral = json!({"commands":[{"replace":{}}]});
    let (receipt, rx) = client
        .submit(Request::parse(&neutral, true, 8).unwrap())
        .await
        .unwrap();
    assert_eq!(rx.await.unwrap().status, Status::Completed);
    assert!(client.poll(receipt.request_id, 0).await.is_err());
    assert_eq!(client.poll(r.request_id, 0).await.unwrap(), report);
    let delayed = json!({"start_us":i64::MAX,"commands":[{"replace":{}}]});
    let (sync_receipt, sync) = client
        .submit(Request::parse(&delayed, true, 8).unwrap())
        .await
        .unwrap();
    let future = || Request::parse(&delayed, false, 8).unwrap();
    assert_eq!(
        client
            .cancel(sync_receipt.request_id)
            .await
            .unwrap_err()
            .code,
        crate::Code::RequestNotFound
    );
    assert_eq!(
        client
            .poll(sync_receipt.request_id, 0)
            .await
            .unwrap_err()
            .code,
        crate::Code::RequestNotFound
    );
    let pending = client.dispatch(future()).await.unwrap();
    assert_eq!(
        client.poll(pending.request_id, 1000).await.unwrap().status,
        Status::Pending
    );
    assert_eq!(
        client.dispatch(future()).await.unwrap_err().code,
        crate::Code::QueueFull
    );
    assert_eq!(client.stop().await.unwrap().cancelled, 2);
    let cancelled = sync.await.unwrap();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(json!(cancelled.reason.unwrap().code), "stop");
    assert!(client.poll(r.request_id, 0).await.is_err());
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_all_frees_capacity_preserves_state_and_reports_request_count() {
    let (input, input_worker) = Input::start(2, 4, 3, silent());
    input.connect(Target::Mock).await.unwrap();
    let command = json!({"commands":[{"patch":{"press":["B"]},"hold_us":60_000_000}]});
    let first = input
        .dispatch(Request::parse(&command, false, 8).unwrap())
        .await
        .unwrap();
    // 1 件目の解除と 2 件目の 2 命令が残る。未送信は 3 命令、取消は 2 要求。
    let delayed = json!({"start_us":i64::MAX,"commands":[{"replace":{}},{"replace":{}}]});
    let second = input
        .dispatch(Request::parse(&delayed, false, 8).unwrap())
        .await
        .unwrap();
    assert!(input.cancel(0).await.is_err());
    assert!(input.poll(first.request_id, -1).await.is_err());
    assert_eq!(input.status().await.unwrap().pending_commands, 3);
    assert_eq!(
        json!(input.cancel_all().await.unwrap()),
        json!({"cancelled":2})
    );
    for id in [first.request_id, second.request_id] {
        let r = input.poll(id, 0).await.unwrap();
        assert_eq!(r.status, Status::Cancelled);
        assert_eq!(json!(r.reason.unwrap().code), "cancel_all");
    }
    let status = input.status().await.unwrap();
    assert!(status.state.unwrap().buttons.contains("B"));
    assert_eq!(status.pending_commands, 0);
    input_worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_keeps_pressed_buttons_stop_releases_and_reopens_admission() {
    let (input, input_worker) = Input::start(2, 2, 3, silent());
    input.connect(Target::Mock).await.unwrap();
    let args = json!({"commands":[{"patch":{"press":["A"]},"hold_us":60_000_000}]});
    let id = input
        .dispatch(Request::parse(&args, false, 8).unwrap())
        .await
        .unwrap()
        .request_id;
    let r = input.cancel(id).await.unwrap();
    assert_eq!(r.status, Status::Cancelled);
    assert_eq!(r.sent, 1);
    assert_eq!(json!(r.reason.unwrap().code), "cancel");
    assert!(
        input
            .status()
            .await
            .unwrap()
            .state
            .unwrap()
            .buttons
            .contains("A")
    );
    input.stop().await.unwrap();
    assert!(
        input
            .status()
            .await
            .unwrap()
            .state
            .unwrap()
            .buttons
            .is_empty()
    );
    let (_, rx) = input
        .submit(Request::parse(&args, true, 8).unwrap())
        .await
        .unwrap();
    let status = input.disconnect().await.unwrap();
    assert_eq!(status.status, InputConnection::Disconnected);
    assert_eq!(status.pending_commands, 0);
    assert!(status.target.is_none() && status.capabilities.is_none());
    assert!(status.state.is_none() && status.error.is_none());
    let r = rx.await.unwrap();
    assert_eq!(r.status, Status::Cancelled);
    assert_eq!(json!(r.reason.unwrap().code), "disconnect");
    input_worker.begin_shutdown().await.unwrap();
}

#[test]
fn replace_controls_only_current_state() {
    let mut s = mock();
    let a = dispatch(
        &mut s,
        json!({"start_us":0,"commands":[
            {"patch":{"press":["A"]},"hold_us":30},
            {"offset_us":10,"patch":{"press":["B"]}},
            {"offset_us":20,"replace":{"buttons":["A"]}}
        ]}),
    );
    for held in [json!(["A"]), json!(["A", "B"]), json!(["A"]), json!([])] {
        s.send_next();
        assert_eq!(json!(s.status().state.unwrap().buttons), held)
    }
    assert_eq!(s.result(a).unwrap().borrow().sent, 4);
    assert!(Request::parse(&json!({"commands":[{"replace":true}]}), false, 8).is_err());
}

#[test]
fn impossible_deadlines_are_rejected_before_device_lookup() {
    for (row, pointer) in [
        (json!({"replace":{},"offset_us":1}), "/commands/0/offset_us"),
        (
            json!({"patch":{"press":["A"]},"hold_us":1}),
            "/commands/0/hold_us",
        ),
    ] {
        let raw = json!({"start_us":i64::MAX, "commands":[row]});
        let err = Request::parse(&raw, false, 8)
            .unwrap()
            .prepare(2)
            .err()
            .unwrap();
        assert_eq!(err.pointer.as_deref(), Some(pointer));
    }
}

#[test]
fn relative_start_uses_owner_clock_and_preserves_the_last_valid_capture() {
    let raw = json!({"commands":[{"patch":{"press":["A"]},"offset_us":2,"hold_us":3}],
                     "capture_offsets_us":[0,4]});
    let prepare = || Request::parse(&raw, true, 8).unwrap().prepare(2).unwrap();
    let plan = prepare().plan(i64::MAX - 5, Protocol::Mock, 2).unwrap();
    assert_eq!(plan.start, i64::MAX - 5);
    assert_eq!(plan.actions[1].0, i64::MAX);
    let err = prepare()
        .plan(i64::MAX - 4, Protocol::Mock, 2)
        .err()
        .unwrap();
    assert_eq!(err.pointer.as_deref(), Some("/commands/0/hold_us"));
}

#[test]
fn held_replace_only_releases_active_controls() {
    let mut s = mock();
    dispatch(
        &mut s,
        json!({"commands":[
            {"replace":{"buttons":["X"],"touch":[0,0],"left":[0,0],"dpad":"CENTER"},"hold_us":10},
            {"offset_us":1,"patch":{"press":["L"],"left":[12,0],"dpad":"UP"}}
        ]}),
    );
    s.send_next();
    assert_eq!(json!(s.status().state)["touch"], json!([0, 0]));
    s.send_next();
    s.send_next();
    assert_eq!(
        json!(s.status().state),
        json!({
            "buttons":["L"],"dpad":"UP","left":[12,0],"right":[0,0],"touch":[]
        })
    );
}

#[test]
fn held_patch_does_not_repeat_an_explicit_release() {
    let mut s = mock();
    let id = dispatch(
        &mut s,
        json!({"commands":[
            {"at_us":1,"patch":{"press":["A"]}},
            {"at_us":2,"patch":{"release":["A"],"dpad":"UP","right":[-100,5],"touch":[]},"hold_us":10},
            {"at_us":3,"patch":{"press":["A"],"touch":[10,20]}}
        ]}),
    );
    s.send_next();
    s.send_next();
    assert_eq!(
        json!(s.status().state),
        json!({
            "buttons":[],"dpad":"UP","left":[0,0],"right":[-100,5],"touch":[]
        })
    );
    s.send_next();
    assert_eq!(s.next_due(), Some(12));
    s.send_next();
    assert_eq!(s.result(id).unwrap().borrow().sent, 4);
    assert_eq!(
        json!(s.status().state),
        json!({
            "buttons":["A"],"dpad":"CENTER","left":[0,0],"right":[0,0],"touch":[10,20]
        })
    );
}

#[test]
fn invalid_control_combinations_are_rejected_before_scheduling() {
    for bad in [
        json!({"patch":{"press":[]}}),
        json!({"patch":{},"replace":{}}),
        json!({"patch":{"press":["A","A"]}}),
        json!({"replace":{"buttons":["A","A"]}}),
        json!({"patch":{"press":["A"],"release":["A"]}}),
        json!({"patch":{"release":["A"]},"hold_us":1}),
        json!({"patch":{"left":[0,0],"touch":[],"dpad":"CENTER"},"hold_us":1}),
        json!({"replace":{},"hold_us":1}),
        json!({"patch":{"press":null}}),
        json!({"replace":{"buttons":null}}),
        json!({"buttons":{"A":true}}),
        json!({"mode":"replace"}),
    ] {
        let args = json!({"commands":[{"replace":{}},bad]});
        assert!(
            Request::parse(&args, false, 8)
                .and_then(|r| r.prepare(8))
                .is_err(),
            "{args}"
        );
    }
}

#[test]
fn same_device_state_is_a_valid_replace_including_touch_support() {
    for protocol in [
        Protocol::Mock,
        Protocol::ThreeDs,
        Protocol::Ch552,
        Protocol::PokeCon,
    ] {
        let mut state = State::neutral(protocol);
        state.buttons.insert("A".into());
        let snapshot = json!(state);
        assert_eq!(snapshot.get("touch").is_some(), protocol.touch());
        let args = json!({"commands":[{"replace":snapshot}]});
        let mut copy = State::neutral(protocol);
        copy.buttons.insert("X".into());
        let plan = Request::parse(&args, false, 1)
            .unwrap()
            .prepare(1)
            .unwrap()
            .plan(0, protocol, 1)
            .unwrap();
        for (_, cmd) in plan.actions {
            cmd.apply(&mut copy);
        }
        assert_eq!(json!(copy), snapshot);
    }
}

#[test]
fn absolute_sequence_uses_earliest_deadline_without_moving_any_row() {
    let mut args = json!({"commands":[
        {"at_us":20,"patch":{"press":["A"]},"hold_us":7},
        {"at_us":10,"replace":{}}
    ],"capture_offsets_us":[0,16]});
    let plan = |v: &Value| {
        Request::parse(v, true, 8)?
            .prepare(8)?
            .plan(500, Protocol::Mock, 8)
    };
    let p = plan(&args).unwrap();
    assert_eq!(p.start, 10);
    assert_eq!(
        p.actions.iter().map(|a| a.0).collect::<Vec<_>>(),
        [20, 27, 10]
    );
    args["capture_offsets_us"] = json!([17]);
    assert!(plan(&args).is_err());
    args["start_us"] = json!(5);
    args["capture_offsets_us"] = json!([0, 21]);
    let p = plan(&args).unwrap();
    assert_eq!((p.start, p.actions[2].0), (5, 10));
    args["start_us"] = json!(11);
    args["capture_offsets_us"] = json!([]);
    assert!(plan(&args).is_err());
}

#[test]
fn mixed_or_invalid_deadlines_are_rejected_before_scheduling() {
    for cmds in [
        json!([{"replace":{}},{"at_us":0,"replace":{}}]),
        json!([{"at_us":0,"replace":{}},{"replace":{}}]),
        json!([{"at_us":0,"offset_us":0,"replace":{}}]),
        json!([{"at_us":-1,"replace":{}}]),
        json!([{"at_us":i64::MAX,"patch":{"press":["A"]},"hold_us":1}]),
    ] {
        let v = json!({"commands":cmds});
        assert!(
            Request::parse(&v, false, 8)
                .and_then(|r| r.prepare(8))
                .is_err()
        );
    }
}
