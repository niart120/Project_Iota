"""Windows mock input timing. Run from the repository root with Python 3.12+."""

import hashlib
import json
import sys
import time
from contextlib import nullcontext
from pathlib import Path

from soak import launch, now, post, stop, streams, summary

STREAM_SECONDS = 3


def compete(port, due, observe):
    # 2 秒間の操作列に重ねる。負荷側の命令は全て将来に予約して取り消す。
    patch = {
        "press": ["A", "X"],
        "release": ["B", "Y"],
        "left": [-10, 30],
        "right": [20, 10],
        "dpad": "UP",
        "touch": [10, 20],
    }
    batch = {"commands": [{"offset_us": 60_000_000, "patch": patch}] * 1024}
    windows = []
    for i in range(65):
        target = due + 10_000 + i * 30_000
        time.sleep(max(0, target - now()) / 1e6)
        start = now()
        receipt = post(port, "input/dispatch", batch)
        key = {"request_id": receipt["request_id"]}
        result = post(port, "input/cancel", key)
        end = now()
        assert result["request_id"] == key["request_id"] and result["total"] == 1024
        assert result["status"] == "cancelled" and result["reason"]["code"] == "cancel"
        assert result["sent"] == 0 and result["sent_us"] == []
        windows.append(dict(**key, target=target, start=start, end=end))
        if observe and i in (0, 33):
            reply = post(
                port,
                "mcp",
                {
                    "jsonrpc": "2.0",
                    "id": i + 1,
                    "method": "tools/call",
                    "params": {"name": "observe", "arguments": {}},
                },
            )
            assert reply["result"]["content"][0]["type"] == "image"
            windows[-1]["observed"] = now()
    return windows


def verify_events(run, report, windows, due, step):
    # 受付と送信の行は別要求のものが交互に現れる。
    requests = []
    sent = report["sent_us"]
    index = 0
    reasons = []
    with (run / "events.jsonl").open(encoding="utf8") as f:
        for line in f:
            event = json.loads(line)["data"]
            v = event["value"]
            if event["kind"] == "request":
                requests.append(v["request_id"])
                count = len(sent) if len(requests) == 1 else 1024
                assert len(v["args"]["commands"]) == count
                continue
            assert event["kind"] == "execution" and v["error"] is None
            if "reason" in v:
                reasons.append(v["reason"])
                continue
            assert (
                requests
                and v["request_id"] == report["request_id"]
                and v["index"] == index
            )
            assert v["sent_us"] == sent[index]
            assert v["scheduled_us"] == due + step * index
            assert v["state"]["buttons"] == ([] if index % 2 else ["A"])
            index += 1
    assert requests == [report["request_id"]] + [w["request_id"] for w in windows]
    assert len(set(requests)) == len(requests)
    assert index == len(sent) and reasons == ["connect", "shutdown"]


def measure(exe, root, step, count, load=False, record=False, media=False):
    root.mkdir()
    config = 'input="mock"\n'
    if media:
        config += 'video="mock"\naudio="mock"\n'
    if record:
        config += "[log]\nrequest=true\nexecution=true\n"
    proc, port = launch(exe, root, config)
    try:
        readers = streams(port, root, STREAM_SECONDS) if media else nullcontext()
        with readers as active:
            commands = [
                {
                    "offset_us": i * step,
                    "patch": {"release" if i % 2 else "press": ["A"]},
                }
                for i in range(count)
            ]
            due = now() + 200_000
            receipt = post(
                port, "input/dispatch", {"start_us": due, "commands": commands}
            )
            margin = due - now()
            assert margin > 0 and receipt["start_us"] == due
            windows = compete(port, due, media) if load else []
            result = post(
                port,
                "input/poll",
                {"request_id": receipt["request_id"], "wait_us": 5_000_000},
            )
            assert (
                result["request_id"] == receipt["request_id"]
                and result["status"] == "completed"
            )
            sent = result["sent_us"]
            assert len(sent) == result["sent"] == result["total"] == count
            status = post(port, "status")
            assert not status["recording_errors"]
            assert status["input"]["pending_commands"] == 0
            assert status["input"]["state"]["buttons"] == []
    finally:
        stop(proc)
    samples = [t - due - i * step for i, t in enumerate(sent)]
    overlap = sum(sent[0] <= w["start"] <= w["end"] <= sent[-1] for w in windows)
    data = {
        "due": due,
        "step_us": step,
        "margin_us": margin,
        "report": result,
        "batches": windows,
    }
    if media:
        data["stream_start"] = active[0]
    (root / "timing.json").write_text(json.dumps(data), encoding="utf8")
    stats = summary(samples)
    print(root.name, "us", stats, "margin", margin, "overlap", overlap, flush=True)
    assert overlap == len(windows) and stats["early"] == 0
    assert stats["median"] <= 2000 and stats["p95"] <= 5000 and stats["p99"] <= 10000
    (run,) = (root / "logs").glob("iota-*")
    assert (run / ".finished").is_file()
    if record:
        verify_events(run, result, windows, due, step)
    else:
        assert not (run / "events.jsonl").exists()
    if media:
        start = data["stream_start"]
        assert start <= sent[0] <= sent[-1] <= start + STREAM_SECONDS * 1_000_000
        assert all(w.get("observed", w["end"]) <= sent[-1] for w in windows)
        for name in ("video0", "audio1", "video2", "audio3"):
            window = json.loads((root / f"{name}.jsonl").read_text())
            assert window["missed"] == window["early"] == 0, (name, window)
            assert window["median"] <= 10000 and window["p95"] <= 20000, (name, window)
    return samples


def main(exe, root):
    if not __debug__:
        sys.exit("Run without -O to enable timing and result checks.")
    digest = hashlib.sha256(exe.read_bytes()).hexdigest()
    root.mkdir(parents=True)
    # 同じ条件を逆順でも測り、各試行でサーバーを起動し直す。
    cases = {
        "5ms": {"step": 5107, "count": 300},
        "frame": {"step": 16667, "count": 120},
        "2ms": {"step": 2000, "count": 1000},
        "batch": {"step": 2000, "count": 1000, "load": True},
        "record": {"step": 2000, "count": 1000, "load": True, "record": True},
        "combined": {
            "step": 2000,
            "count": 1000,
            "load": True,
            "record": True,
            "media": True,
        },
    }
    results = {key: [] for key in cases}
    for n, order in enumerate((cases, reversed(cases)), 1):
        for key in order:
            results[key].extend(measure(exe, root / f"{key}-{n}", **cases[key]))
    stats = {key: summary(values) for key, values in results.items()}
    assert hashlib.sha256(exe.read_bytes()).hexdigest() == digest
    report = {"sha256": digest, "input_us": stats}
    (root / "summary.json").write_text(json.dumps(report, indent=2), encoding="utf8")
    print(report)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
