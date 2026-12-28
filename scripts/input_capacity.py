"""Exercise the default mock input capacity across HTTP and MCP, including shutdown."""

import json
import sys
from pathlib import Path

from soak import launch, post, stop


def tool(port, name, args):
    reply = post(
        port,
        "mcp",
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": args},
        },
    )
    return reply["result"]


def check_state(port, pending, pressed):
    status = post(port, "input/status")
    assert status["pending_commands"] == pending, status
    assert status["state"]["buttons"] == (["A"] if pressed else []), status


def check_full(port, pressed):
    check_state(port, 16384, pressed)
    extra = {"commands": [{"replace": {}}]}
    try:
        post(port, "input/dispatch", extra)
    except ValueError as error:
        status, body = error.args[0]
        assert status == 409 and json.loads(body)["code"] == "queue_full"
    else:
        raise AssertionError("HTTP accepted a command beyond the limit")
    reply = tool(port, "dispatch", extra)
    assert reply["isError"]
    assert json.loads(reply["content"][0]["text"])["code"] == "queue_full"
    check_state(port, 16384, pressed)


def exercise(port):
    limits = post(port, "status")["limits"]
    assert limits["max_commands"] == 1024 and limits["max_pending_commands"] == 16384
    press = post(port, "input/act", {"commands": [{"patch": {"press": ["A"]}}]})
    batch = {"commands": [{"offset_us": 60_000_000, "patch": {"press": ["B"]}}] * 1024}
    ids = []
    for mode in ("cancel_all", "stop", "shutdown"):
        group = []
        for i in range(16):
            if i % 2 == 0:
                receipt = post(port, "input/dispatch", batch)
            else:
                receipt = tool(port, "dispatch", batch)["structuredContent"]
            group.append(receipt["request_id"])
        ids.extend(group)
        check_full(port, mode != "shutdown")
        if mode == "shutdown":
            break
        if mode == "cancel_all":
            # HTTP で受理した 1 要求を MCP から取り消す。残りは HTTP で一括取消。
            reply = tool(port, "cancel", {"request_id": group[0]})
            assert reply["_meta"]["sent_us"] == []
            check_state(port, 15360, True)
            assert post(port, "input/cancel_all")["cancelled"] == 15
        else:
            assert tool(port, "stop", {})["structuredContent"]["cancelled"] == 16
        check_state(port, 0, mode == "cancel_all")
        for i, key in enumerate(group):
            report = post(port, "input/poll", {"request_id": key})
            assert report["request_id"] == key and report["status"] == "cancelled"
            assert (
                report["total"] == 1024
                and report["sent"] == 0
                and report["sent_us"] == []
            )
            reason = "cancel" if mode == "cancel_all" and i == 0 else mode
            assert report["reason"]["code"] == reason
    assert len(set(ids)) == 48
    return press["request_id"], ids


def main(exe, root):
    if not __debug__:
        sys.exit("Run without -O to enable result checks.")
    root.mkdir(parents=True)
    config = 'input="mock"\n[log]\nrequest=true\nexecution=true\naccess=true\n'
    proc, port = launch(exe, root, config)
    try:
        press, ids = exercise(port)
        assert not post(port, "status")["recording_errors"]
    finally:
        stop(proc)
    (run,) = (root / "logs").glob("iota-*")
    assert (run / ".finished").is_file()
    with (run / "events.jsonl").open(encoding="utf8") as events:
        rows = [json.loads(line)["data"] for line in events]
    assert [e["value"]["request_id"] for e in rows if e["kind"] == "request"] == [
        press,
        *ids,
    ]
    sent = [e["value"] for e in rows if e["kind"] == "execution"]
    assert [e.get("request_id", e.get("reason")) for e in sent] == [
        "connect",
        press,
        "stop",
        "shutdown",
    ]
    assert not sent[-1]["state"]["buttons"] and all(e["error"] is None for e in sent)
    print(
        "48 batches, no scheduled sends, cancel_all=15, stop=16, shutdown at capacity"
    )


if __name__ == "__main__":
    main(sys.argv[1], Path(sys.argv[2]))
