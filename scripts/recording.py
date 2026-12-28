"""Measure mock input with logging enabled and check the files after shutdown."""

import json
import sys
import tempfile
from pathlib import Path

from soak import launch, now, post, stop, summary


def verify(root, expected, request, execution):
    if not request and not execution:
        assert not (root / "logs").exists()
        return
    (run,) = (root / "logs").glob("iota-*")
    assert (run / ".finished").exists()
    with (run / "events.jsonl").open(encoding="utf8") as f:
        records = (json.loads(line)["data"] for line in f)
        if execution:
            assert next(records)["value"]["reason"] == "connect"
        for receipt, args, sent in expected:
            if request:
                event = next(records)
                value = event["value"]
                assert event["kind"] == "request" and value["args"] == args
                assert (
                    value["device"] == "mock"
                    and value["request_id"] == receipt["request_id"]
                )
                assert value["start_us"] == receipt["start_us"]
            if execution:
                for i, stamp in enumerate(sent):
                    event = next(records)
                    value = event["value"]
                    assert event["kind"] == "execution" and value["error"] is None
                    assert (
                        value["request_id"] == receipt["request_id"]
                        and value["index"] == i
                    )
                    assert value["sent_us"] == stamp
                    due = receipt["start_us"] + args["commands"][i].get("offset_us", 0)
                    assert value["scheduled_us"] == due
        if execution:
            assert next(records)["value"]["reason"] == "shutdown"
        assert next(records, None) is None


def measure(exe, root, request, execution):
    patch = {
        "press": ["A", "X"],
        "release": ["B", "Y"],
        "left": [-10, 30],
        "right": [20, 10],
        "dpad": "UP",
        "touch": [10, 20],
    }
    command = {"patch": patch}
    batch = {"commands": [command] + [dict(command, offset_us=60_000_000)] * 1023}
    expected = []
    initial = []
    rtt = []
    proc, port = launch(
        exe,
        root,
        'input="mock"\n[log]\nlevel="off"\n'
        f"request={json.dumps(request)}\nexecution={json.dumps(execution)}\n",
    )
    try:
        for _ in range(36):
            start = now()
            receipt = post(port, "input/dispatch", batch)
            rtt.append(now() - start)
            report = post(port, "input/cancel", {"request_id": receipt["request_id"]})
            assert report["status"] == "cancelled" and report["sent"] == 1
            initial.append(report["sent_us"][0] - receipt["start_us"])
            expected.append((receipt, batch, report["sent_us"]))

        # 同じプロセスで、十分先に受理した予約の精度を別に測る。
        commands = [dict(command, offset_us=i * 2000) for i in range(1000)]
        due = now() + 200_000
        args = {"start_us": due, "commands": commands}
        receipt = post(port, "input/dispatch", args)
        margin = due - now()
        assert margin > 0
        report = post(
            port,
            "input/poll",
            {"request_id": receipt["request_id"], "wait_us": 5_000_000},
        )
        assert report["status"] == "completed" and report["sent"] == len(commands)
        expected.append((receipt, args, report["sent_us"]))
        scheduled = [t - due - i * 2000 for i, t in enumerate(report["sent_us"])]
        assert min(initial + scheduled) >= 0
        assert not post(port, "status")["recording_errors"]
    finally:
        stop(proc)
    verify(root, expected, request, execution)
    return {
        "exe": exe,
        "request": request,
        "execution": execution,
        "first_us": summary(initial),
        "rtt_us": summary(rtt),
        "margin_us": margin,
        "scheduled_us": summary(scheduled),
    }


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("usage: python scripts/recording.py EXE [EXE ...]")
    for binary in sys.argv[1:]:
        for req, run in [(False, False), (True, False), (False, True), (True, True)]:
            with tempfile.TemporaryDirectory(dir="target") as temp:
                print(json.dumps(measure(binary, Path(temp), req, run)), flush=True)
