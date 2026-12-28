"""Process-level failure checks. --mock-only skips camera enumeration."""

import http.client
import json
import signal
import socket
import sys
import tempfile
import time
from pathlib import Path

from soak import launch, post, stop


def paused_receiver(port):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=4)
    conn.connect()
    conn.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 16384)
    conn.request("GET", "/api/v1/video/stream")
    r = conn.getresponse()
    assert r.status == 200
    time.sleep(0.9)
    assert post(port, "video/status")["status"] == "connected"
    assert post(port, "input/act", {"commands": [{"replace": {}}]})["sent"] == 1
    other = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    other.request("GET", "/api/v1/video/stream")
    assert len(other.getresponse().read(1920 * 1080 * 3)) == 1920 * 1080 * 3
    other.close()
    try:
        for _ in range(8):
            data = r.read(1920 * 1080 * 3)
            if not data:
                break
        else:
            raise AssertionError("stalled connection remained open")
    except (http.client.IncompleteRead, ConnectionResetError):
        pass
    conn.close()


def verify_diagnostics(root):
    # Network input may contain real line breaks after JSON decoding.
    marker = "probe\r\n\x1b[31mcontinued"
    console = root / "diagnostic-console.txt"
    with console.open("wb") as stderr:
        proc, port = launch(
            sys.argv[1],
            root,
            'video="mock"\nmock_width=32\nmock_height=24\n[log]\nlevel="warn"\npath="diagnostic-test"\n',
            stderr=stderr,
        )
        try:
            try:
                post(port, "clock", {marker: 1})
            except ValueError as e:
                status, body = e.args[0]
                assert status == 400 and marker in json.loads(body)["detail"]
            else:
                raise AssertionError("unknown argument accepted")
            args = {"after_us": 2**53 - 1, "wait_us": 0}
            try:
                post(port, "video/observe", args)
            except ValueError as e:
                assert json.loads(e.args[0][1])["code"] == "frame_not_ready"
            else:
                raise AssertionError("future frame returned")
            result = post(
                port,
                "mcp",
                {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "observe", "arguments": args},
                },
            )["result"]
            assert result["isError"]
            assert json.loads(result["content"][0]["text"])["code"] == "frame_not_ready"
        finally:
            stop(proc)
    log = next((root / "diagnostic-test").glob("*/diagnostics.jsonl"))
    (row,) = log.read_text(encoding="utf8").splitlines()
    assert marker in json.loads(row)["data"]["message"]
    (line,) = console.read_bytes().splitlines()
    assert b"probe" in line and b"continued" in line and b"\x1b" not in line
    print("single-line console, intact JSONL and observation level passed")


def verify(root):
    verify_diagnostics(root)
    mock_only = "--mock-only" in sys.argv
    (root / "collision").write_text("file")
    proc, port = launch(
        sys.argv[1],
        root,
        'input="mock"\nvideo="mock"\ntimeout_us=200000\n[log]\npath="collision"\n',
    )
    try:
        assert "diagnostics" in post(port, "status")["recording_errors"]
        paused_receiver(port)
        print("log failure and stalled receiver isolated")
    finally:
        stop(proc)

    # Force a failure when creating the end marker after HTTP has stopped.
    with (root / "stderr.txt").open("wb") as stderr:
        proc, port = launch(sys.argv[1], root, '[log]\npath="cleanup"\n', stderr=stderr)
        try:
            deadline = time.monotonic() + 3
            while not (runs := list((root / "cleanup").glob("iota-*"))):
                assert time.monotonic() < deadline
                time.sleep(0.01)
            (runs[0] / ".finished").mkdir()
            assert not post(port, "status")["recording_errors"]
        finally:
            stop(proc)
    assert b"cleanup:" in (root / "stderr.txt").read_bytes()
    print("cleanup failure reported on stderr after shutdown")

    # Even a nonexistent camera ID would enumerate the host's devices.
    video = "" if mock_only else 'video="camera:nonexistent"\n'
    proc, port = launch(
        sys.argv[1],
        root,
        f'input="mock"\n{video}[log]\nexecution=true\nruns=1\n',
    )
    pending = socket.create_connection(("127.0.0.1", port))
    try:
        if not mock_only:
            assert post(port, "video/status")["error"]
            print("startup failure isolated")
        post(
            port,
            "input/dispatch",
            {"commands": [{"patch": {"press": ["A"]}, "hold_us": 60_000_000}]},
        )
        deadline = time.monotonic() + 3
        while "A" not in post(port, "input/status")["state"]["buttons"]:
            assert time.monotonic() < deadline
            time.sleep(0.01)
        pending.sendall(
            f"POST /api/v1/clock HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 64\r\n\r\n{{".encode()
        )
    finally:
        stop(proc)
        pending.close()
    run = next((root / "logs").iterdir())
    last = json.loads(
        (run / "events.jsonl").read_text(encoding="utf8").splitlines()[-1]
    )["data"]["value"]
    assert last["reason"] == "shutdown" and not last["state"]["buttons"]
    print("unfinished body aborted, shutdown neutral logged")
    proc, port = launch(
        sys.argv[1],
        root,
        'input="mock"\nvideo="mock"\naudio="mock"\nmock_width=32\nmock_height=24\n'
        "mock_fps=1\ntimeout_us=500000\n[log]\nruns=1\nrequest=true\nexecution=true\n",
    )
    try:
        # Startup probing may outlast the first 500 ms capture deadline on Windows.
        # Arm the input first and time out a fresh generation.
        post(port, "video/disconnect")
        audio = post(port, "audio/status")
        assert audio["status"] == "connected"
        queued = post(
            port,
            "input/dispatch",
            {"commands": [{"offset_us": 1_200_000, "patch": {"press": ["B"]}}]},
        )
        key = {"request_id": queued["request_id"]}
        active = post(port, "video/connect", {"device": "mock"})
        assert active["status"] == "connected" and active["error"] is None
        generation = active["format"]["generation"]
        deadline = time.monotonic() + 4
        while (video := post(port, "video/status"))["status"] == "connected":
            assert time.monotonic() < deadline, "expected capture timeout"
            time.sleep(0.01)
        # The timeout can be visible before the capture thread finishes releasing.
        assert video["device"] == "mock" and video["error"] and video["format"] is None
        assert video["status"] in ("releasing", "failed"), video
        assert post(port, "input/poll", key)["status"] == "pending"
        completed = post(port, "input/poll", dict(key, wait_us=3_000_000))
        assert completed["status"] == "completed" and completed["sent"] == 1
        due = queued["start_us"] + 1_200_000
        assert completed["sent_us"][0] >= due
        assert post(port, "input/status")["state"]["buttons"] == ["B"]
        assert post(port, "audio/status") == audio
        final_video = post(port, "video/status")
        assert final_video == dict(video, status="failed"), (video, final_video)
        post(port, "video/disconnect")
        reopened = post(port, "video/connect", {"device": "mock"})
        assert reopened["status"] == "connected" and reopened["error"] is None
        assert reopened["format"]["generation"] != generation
        post(port, "video/disconnect")
    finally:
        stop(proc)
    assert not (run / "diagnostics.jsonl").exists() and (run / "events.jsonl").exists()
    diagnostics = next((root / "logs").glob("*/diagnostics.jsonl"))
    assert (diagnostics.parent / ".finished").exists()
    rows = [
        json.loads(line) for line in diagnostics.read_text(encoding="utf8").splitlines()
    ]
    events = [
        json.loads(line)["data"]
        for line in (diagnostics.parent / "events.jsonl")
        .read_text(encoding="utf8")
        .splitlines()
    ]
    records = [
        e for e in events if e["value"].get("request_id") == queued["request_id"]
    ]
    assert [e["kind"] for e in records] == ["request", "execution"]
    receipt, sent = [e["value"] for e in records]
    faults = [
        r
        for r in rows
        if r["data"]["level"] == "error" and r["at_us"] >= receipt["accepted_us"]
    ]
    assert [r["data"]["message"] for r in faults] == [video["error"]], rows
    assert receipt["accepted_us"] < faults[0]["at_us"] < sent["sent_us"]
    assert sent["sent_us"] == completed["sent_us"][0]
    assert sent["error"] is None and sent["scheduled_us"] == due
    neutral = events[-1]["value"]
    assert neutral["reason"] == "shutdown" and not neutral["state"]["buttons"]
    print(
        "capture timeout, queued input execution, independent audio, reopen and log retention passed"
    )
    proc, port = launch(sys.argv[1], root, 'shutdown_us=1\nvideo="mock"\nmock_fps=1\n')
    try:
        time.sleep(0.1)
        proc.send_signal(signal.CTRL_BREAK_EVENT)
        assert proc.wait(5) == 2
    finally:
        if proc.poll() is None:
            proc.kill()
    print("shutdown deadline returned code 2")


with tempfile.TemporaryDirectory(dir="target") as folder:
    verify(Path(folder))
