"""Measure HTTP still-image responses and deferred PNG saving on the Windows mock."""

import hashlib
import http.client
import json
import struct
import sys
from pathlib import Path

from soak import launch, now, post, stop, summary, usage

WARMUP = 3
COUNT = 60


def check_png(data, width, height):
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    assert struct.unpack_from(">II", data, 16) == (width, height)
    assert data.endswith(b"\x00\x00\x00\x00IEND\xaeB\x60\x82")


def measure(exe, root, fmt, width, save):
    root.mkdir()
    height = width * 9 // 16
    config = (
        'video="mock"\nmock_width=1920\nmock_height=1080\nmock_fps=60\n'
        f"[log]\nimages={str(save).lower()}\nobservation=true\n"
    )
    proc, port = launch(exe, root, config)
    samples = []
    try:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        args = json.dumps({"format": fmt, "max_width": width, "after_us": 0})
        headers = {"Content-Type": "application/json"}
        generation = post(port, "video/format")["generation"]
        # 同じ接続で応答ごとに次の要求を送る。取得済みの同一フレームも対象。
        for i in range(WARMUP + COUNT):
            start = now()
            conn.request("POST", "/api/v1/video/observe", args, headers)
            reply = conn.getresponse()
            data = reply.read()
            elapsed = now() - start
            assert reply.status == 200
            assert reply.headers["X-Iota-Generation"] == generation
            assert int(reply.headers["X-Iota-Width"]) == width
            assert int(reply.headers["X-Iota-Height"]) == height
            if fmt == "png":
                assert reply.headers["Content-Type"] == "image/png"
                check_png(data, width, height)
            else:
                assert reply.headers["Content-Type"] == "application/octet-stream"
                assert len(data) == width * height * 3
            if i >= WARMUP:
                samples.append(
                    dict(
                        elapsed_us=elapsed,
                        at_us=int(reply.headers["X-Iota-At-Us"]),
                        size=len(data),
                        **usage(proc),
                    )
                )
        conn.close()
        assert not post(port, "status")["recording_errors"]
    finally:
        start = now()
        stop(proc)
        shutdown_us = now() - start

    (run,) = (root / "logs").glob("iota-*")
    assert (run / ".finished").is_file()
    events = [
        json.loads(line)["data"]["value"]
        for line in (run / "events.jsonl").read_text(encoding="utf8").splitlines()
    ]
    assert len(events) == COUNT + WARMUP
    assert [e["at_us"] for e in events[WARMUP:]] == [s["at_us"] for s in samples]
    saved = list((run / "images").glob("*.png"))
    assert len(saved) == (len(events) if save else 0)
    for e in events:
        if save:
            check_png((run / e["image"]).read_bytes(), width, height)
        else:
            assert "image" not in e
    (root / "samples.json").write_text(json.dumps(samples), encoding="utf8")
    return {
        "response_us": summary([s["elapsed_us"] for s in samples]),
        "frames": len({s["at_us"] for s in samples}),
        "max_rss": max(s["rss"] for s in samples),
        "saved_bytes": sum(p.stat().st_size for p in saved),
        "shutdown_us": shutdown_us,
    }


def main(exe, root):
    if not __debug__:
        sys.exit("Run without -O to enable result checks.")
    root.mkdir(parents=True)
    digest = hashlib.sha256(exe.read_bytes()).hexdigest()
    results = {}
    for width in (640, 1920):
        for fmt in ("raw", "png"):
            for save in (False, True):
                name = f"{fmt}-{width}" + ("-save" if save else "")
                results[name] = measure(exe, root / name, fmt, width, save)
                print(name, results[name], flush=True)
    assert hashlib.sha256(exe.read_bytes()).hexdigest() == digest
    report = {"sha256": digest, "cases": results}
    (root / "summary.json").write_text(json.dumps(report, indent=2), encoding="utf8")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
