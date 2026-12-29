use super::*;

// HTTP と MCP で同じ予約を交互に操作する。MCP のテキストに起動 ID を重ねない。
async fn accepted(r: &Router, mcp: bool, op: &str, args: Value, instance: &Value) -> Value {
    if !mcp {
        let result = http(r, op, &args, 200).await;
        assert_eq!(&result["instance_id"], instance);
        return result;
    }
    let name = if op == "act" { "act_and_observe" } else { op };
    let reply = tool(r, name, args).await;
    assert_eq!(reply["isError"], false, "{reply}");
    assert_eq!(&reply["_meta"]["instance_id"], instance);
    assert!(!reply["content"].to_string().contains("instance_id"));
    let result = &reply["structuredContent"];
    assert!(result.get("instance_id").is_none());
    if op == "poll" {
        result["input"].clone()
    } else {
        result.clone()
    }
}

#[tokio::test]
async fn both_protocols_report_the_same_instance_with_or_without_a_condition() {
    let (s, r, worker) = fixture();
    let id = &request(&r, "POST", "/api/v1/status", "{}", 200).await["instance_id"];
    assert!(id.as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(
        &tool(&r, "status", json!({})).await["structuredContent"]["instance_id"],
        id
    );
    for guard in [json!({}), json!({"instance_id":id})] {
        for mcp in [false, true] {
            let stop = accepted(&r, mcp, "stop", guard.clone(), id).await;
            assert_eq!(stop["cancelled"], 0);
            s.input.connect(input::Target::Mock).await.unwrap();
            let mut seq = guard.clone();
            seq["commands"] = json!([{"replace":{"buttons":["A"]}}]);
            accepted(&r, mcp, "act", seq.clone(), id).await;
            seq["start_us"] = json!(i64::MAX);
            let job = accepted(&r, mcp, "dispatch", seq, id).await;
            let mut key = guard.clone();
            key["request_id"] = job["request_id"].clone();
            let pending = accepted(&r, !mcp, "poll", key.clone(), id).await;
            assert_eq!(pending["status"], "pending");
            let cancelled = accepted(&r, !mcp, "cancel", key.clone(), id).await;
            assert_eq!(cancelled["reason"]["code"], "cancel");
            for op in ["poll", "cancel"] {
                let history = accepted(&r, mcp, op, key.clone(), id).await;
                for field in ["request_id", "status", "reason", "sent", "total"] {
                    assert_eq!(history[field], cancelled[field]);
                }
            }
            assert_eq!(
                accepted(&r, mcp, "cancel_all", guard.clone(), id).await["cancelled"],
                0
            );
            s.input.disconnect().await.unwrap();
        }
    }
    worker.begin_shutdown().await.unwrap();
}

async fn http(r: &Router, op: &str, args: &Value, status: u16) -> Value {
    request(
        r,
        "POST",
        &format!("/api/v1/input/{op}"),
        args.to_string(),
        status,
    )
    .await
}

async fn rejected(r: &Router, op: &str, args: Value, status: u16, code: &str) -> Value {
    let problem = http(r, op, &args, status).await;
    assert_eq!(problem["status"], status);
    assert_eq!(problem["code"], code, "{problem}");
    let name = if op == "act" { "act_and_observe" } else { op };
    let reply = tool(r, name, args).await;
    assert_eq!(mcp_problem(&reply), problem);
    assert!(reply.get("structuredContent").is_none());
    assert!(reply.get("_meta").is_none());
    assert_eq!(reply["content"].as_array().unwrap().len(), 1);
    problem
}

#[tokio::test]
async fn guarded_cancel_preserves_the_running_jobs_send_times_and_final_reason() {
    let (s, r, worker) = fixture();
    s.input.connect(input::Target::Mock).await.unwrap();
    let instance = ids::instance();
    // 先頭は期限到来済み、解除は未到来。実時間の待機を挟まず途中の状態を調べる。
    let seq = json!({"instance_id":instance,"commands":[
        {"at_us":0,"replace":{"buttons":["A"]}},
        {"at_us":i64::MAX,"replace":{}}
    ]});
    let job = http(&r, "dispatch", &seq, 200).await;
    let key = json!({"instance_id":instance,"request_id":job["request_id"]});
    let running = http(&r, "poll", &key, 200).await;
    assert_eq!(running["instance_id"], instance);
    assert_eq!(running["status"], "running");
    assert_eq!(running["sent"], 1);
    let mut wrong = key.clone();
    wrong["instance_id"] = json!(format!(" {instance} "));
    rejected(&r, "cancel", wrong, 409, "instance_mismatch").await;
    assert_eq!(http(&r, "poll", &key, 200).await, running);
    let cancelled = tool(&r, "cancel", key.clone()).await;
    assert_eq!(cancelled["_meta"]["instance_id"], instance);
    assert_eq!(cancelled["_meta"]["sent_us"], running["sent_us"]);
    let saved = http(&r, "poll", &key, 200).await;
    assert_eq!(saved["reason"]["code"], "cancel");
    assert_eq!(saved["sent_us"], running["sent_us"]);
    assert_eq!(saved, http(&r, "cancel", &key, 200).await);
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_instance_cannot_touch_held_input_or_a_full_queue() {
    let (s, r, worker) = fixture_with(|c| c.max_pending = 1);
    let press = json!({"commands":[{"replace":{"buttons":["A"]}}]});
    let mut stale = press.clone();
    stale["instance_id"] = json!("old");
    rejected(&r, "dispatch", stale, 409, "instance_mismatch").await;
    s.input.connect(input::Target::Mock).await.unwrap();
    http(&r, "act", &press, 200).await;
    let job = http(
        &r,
        "dispatch",
        &json!({"start_us":i64::MAX,"commands":[{"replace":{}}]}),
        200,
    )
    .await;
    let before = http(&r, "status", &json!({}), 200).await;
    assert_eq!(before["state"]["buttons"], json!(["A"]));
    assert_eq!(before["pending_commands"], 1);
    for (op, mut args) in [
        ("act", json!({"commands":[{"replace":{}}]})),
        ("dispatch", press),
        (
            "poll",
            json!({"request_id":job["request_id"],"wait_us":1_000_000}),
        ),
        ("cancel", json!({"request_id":job["request_id"]})),
        ("poll", json!({"request_id":"unknown"})),
        ("cancel", json!({"request_id":"unknown"})),
        ("cancel_all", json!({})),
        ("stop", json!({})),
    ] {
        for bad in [
            json!(""),
            Value::Null,
            json!(2),
            json!(false),
            json!([]),
            json!({}),
        ] {
            args["instance_id"] = bad;
            let p = rejected(&r, op, args.clone(), 400, "invalid_argument").await;
            assert_eq!(p["pointer"], "/instance_id");
        }
        args["instance_id"] = json!("old");
        let p = rejected(&r, op, args, 409, "instance_mismatch").await;
        assert_eq!(p["pointer"], "/instance_id");
        assert_eq!(p["type"], "urn:iota:instance_mismatch");
    }
    assert_eq!(http(&r, "status", &json!({}), 200).await, before);
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn static_checks_precede_instance_and_lookup() {
    let (_, r, worker) = fixture();
    for (op, args) in [
        ("act", json!({"commands":[]})),
        (
            "dispatch",
            json!({"commands":[{"patch":{"press":["A"]},"offset_us":-1}]}),
        ),
        ("poll", json!({"request_id":"unknown","wait_us":-1})),
        ("cancel", json!({"request_id":""})),
    ] {
        let mut args = args;
        args["instance_id"] = json!("old");
        rejected(&r, op, args, 400, "invalid_argument").await;
    }
    for op in ["poll", "cancel"] {
        rejected(
            &r,
            op,
            json!({"request_id":"unknown","instance_id":ids::instance()}),
            404,
            "request_not_found",
        )
        .await;
    }
    let reply = tool(
        &r,
        "act_and_observe",
        json!({"commands":[{"replace":{}}],"instance_id":"old","capture_offsets_us":[0]}),
    )
    .await;
    assert_eq!(mcp_problem(&reply)["pointer"], "/capture_offsets_us/0");
    worker.begin_shutdown().await.unwrap();
}
