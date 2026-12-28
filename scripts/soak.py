"""Windows acceptance harness. Run from repository root with Python 3.12+."""

import ctypes as c
import hashlib
import http.client
import json
import math
import multiprocessing as mp
import os
import pathlib
import platform
import signal
import socket
import struct
import subprocess
import sys
import time
from contextlib import contextmanager
from datetime import UTC, datetime


def expected_formats(video, audio):
    return {
        "width": 1920,
        "height": 1080,
        "fps": 60,
        "pixel_format": "bgr24",
    }.items() <= video.items() and {
        "rate": 48000,
        "channels": 2,
        "sample": "s16le",
    }.items() <= audio.items()


def now():
    return time.perf_counter_ns() // 1000


def post(port, op, args=None):
    with_client = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        with_client.request(
            "POST",
            "/api/v1/" + op if op != "mcp" else "/mcp",
            json.dumps(args or {}),
            {
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            },
        )
        resp = with_client.getresponse()
        body = resp.read()
        if resp.status != 200:
            raise ValueError((resp.status, body[:512]))
        return json.loads(body)
    finally:
        with_client.close()


def summary(samples):
    samples.sort()
    return (
        dict(
            n=len(samples),
            early=sum(v < 0 for v in samples),
            **{
                k: samples[math.ceil(p * len(samples)) - 1]
                for k, p in zip(("median", "p95", "p99", "max"), (0.5, 0.95, 0.99, 1))
            },
        )
        if samples
        else {"n": 0}
    )


def marker(kind, buf):
    stride = 1 if kind == "video" else 2
    bits = sum((b & 1) << i for i, b in enumerate(buf[: 128 * stride : stride]))
    return bits % 2**64, bits >> 64


def write_window(rows, output, samples, elapsed, first, last, missed, max_gap):
    # Publish the row only after its complete binary payload is readable.
    output.write(struct.pack(f"<{len(samples)}q", *samples))
    output.flush()
    row = {
        "s": elapsed,
        "missed": missed,
        "first_seq": first,
        "seq": last,
        "max_gap_us": max_gap,
        **summary(samples),
    }
    print(json.dumps(row), file=rows, flush=True)


def read(port, kind, seconds, out, ready, gate):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    client.request("GET", "/api/v1/" + kind + "/stream")
    r = client.getresponse()
    assert r.status == 200
    buf = bytearray(1920 * 1080 * 3 if kind == "video" else 1920)
    ready.set()
    last = None
    missed = 0
    samples = []
    start = None
    max_gap = 0
    with out.open("w") as f, out.with_suffix(".i64").open("wb") as raw:
        while True:
            n = r.readinto(buf)
            end = now()
            assert n == len(buf), n
            if not gate.value or end < gate.value:
                continue
            if start is None:
                start = gate.value
                previous = start
                until = start + seconds * 1000000
                checkpoint = min(start + 60000000, until)
            seq, stamp = marker(kind, buf)
            assert 0 < stamp <= end and (last is None or seq > last), (
                seq,
                last,
                stamp,
                end,
            )
            if not samples:
                first = seq
            max_gap = max(max_gap, end - previous)
            previous = end
            if last is not None:
                missed += seq - last - 1
            last = seq
            samples.append(end - stamp)
            if end >= checkpoint:
                write_window(
                    f, raw, samples, (end - start) / 1e6, first, seq, missed, max_gap
                )
                max_gap = 0
                if end >= until:
                    break
                checkpoint = min(checkpoint + 60000000, until)
                samples = []
                missed = 0
    client.close()


def usage(proc):
    handle = c.c_void_p(int(proc._handle))
    handles = c.c_ulong()
    assert c.windll.kernel32.GetProcessHandleCount(handle, c.byref(handles))
    # PROCESS_MEMORY_COUNTERS_EX on Windows x64. SIZE_T fields follow two DWORDs.
    metrics = (c.c_uint64 * 10)()
    assert c.windll.psapi.GetProcessMemoryInfo(handle, metrics, c.sizeof(metrics))
    times = [c.c_uint64() for _ in range(4)]
    assert c.windll.kernel32.GetProcessTimes(handle, *map(c.byref, times))
    return {
        "handles": handles.value,
        "rss": metrics[2],
        "private_bytes": metrics[9],
        "cpu_s": (times[2].value + times[3].value) / 1e7,
    }


def launch(exe, root, config, *, stderr=None):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    cfg = root / "config.toml"
    cfg.write_text(f"port={port}\n" + config)
    proc = subprocess.Popen(
        [exe, "--config", cfg],
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
        stderr=stderr,
    )
    try:
        for _ in range(100):
            assert proc.poll() is None
            try:
                post(port, "clock")
                return proc, port
            except OSError:
                time.sleep(0.05)
        raise TimeoutError()
    except BaseException:
        if proc.poll() is None:
            proc.kill()
        raise


def stop(proc):
    try:
        proc.send_signal(signal.CTRL_BREAK_EVENT)
        assert proc.wait(15) == 0
    finally:
        if proc.poll() is None:
            proc.kill()


@contextmanager
def streams(port, root, seconds):
    children = []
    try:
        gate = mp.Value("q", 0)
        for i, kind in enumerate(["video", "audio"] * 2):
            ready = mp.Event()
            child = mp.Process(
                target=read,
                args=(port, kind, seconds, root / f"{kind}{i}.jsonl", ready, gate),
            )
            child.start()
            children.append(child)
            assert ready.wait(12)
        start = gate.value = now()
        yield start, children
        for child in children:
            child.join(15)
            assert child.exitcode == 0
    finally:
        for child in children:
            if child.is_alive():
                child.terminate()


def run(exe, root, seconds):
    if not __debug__ or seconds <= 0:
        sys.exit("Use a positive duration in seconds and run without -O.")
    root.mkdir(parents=True)
    print(
        platform.platform(),
        os.environ.get("PROCESSOR_IDENTIFIER"),
        os.cpu_count(),
        root,
        flush=True,
    )
    root_config = 'input="mock"\nvideo="mock"\naudio="mock"\n[log]\naccess=true\naccess_bytes=65536\nfiles=3\nruns=1\n'
    with (root / "stderr.txt").open("wb") as stderr:
        proc, port = launch(exe, root, root_config, stderr=stderr)
        measure(proc, port, root, seconds, exe)
    print("normal shutdown", flush=True)


def save_run(root, result):
    tmp = root / "run.json.tmp"
    tmp.write_text(json.dumps(result, indent=2), encoding="utf8")
    tmp.replace(root / "run.json")


def measure(proc, port, root, seconds, exe):
    result = {
        "seconds": seconds,
        "completed": False,
        "exit_code": None,
        "pid": proc.pid,
    }
    try:
        result.update(
            sha256=hashlib.sha256(pathlib.Path(exe).read_bytes()).hexdigest(),
            platform=platform.platform(),
            cpu=os.environ.get("PROCESSOR_IDENTIFIER"),
            cores=os.cpu_count(),
        )
        video = post(port, "video/format")
        audio = post(port, "audio/format")
        result.update(video=video, audio=audio)
        assert expected_formats(video, audio)
        with (
            streams(port, root, seconds) as (start, children),
            (root / "input.jsonl").open("w") as f,
        ):
            result.update(
                start_us=start,
                start_utc=datetime.now(UTC).isoformat(),
                baseline=usage(proc),
            )
            save_run(root, result)
            for i in range(seconds):
                time.sleep(max(0, (start + i * 1000000 - now()) / 1e6))
                assert all(p.exitcode is None for p in children)
                due = now() + 200000
                req = post(
                    port,
                    "input/dispatch",
                    {
                        "commands": [
                            {"at_us": due, "patch": {"press": ["A"]}, "hold_us": 50000}
                        ],
                    },
                )
                margin = due - now()
                assert req["start_us"] == due
                observe_start = now()
                m = post(
                    port,
                    "mcp",
                    {
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "observe"},
                    },
                )
                observe_end = now()
                assert not m["result"].get("isError")
                assert m["result"]["content"][0]["type"] == "image"
                image = m["result"]["_meta"]["captures"][0]["image"]
                assert image["generation"] == video["generation"]
                p = post(
                    port,
                    "input/poll",
                    {"request_id": req["request_id"], "wait_us": 2000000},
                )
                assert p["status"] == "completed" and p["sent"] == 2
                assert p["request_id"] == req["request_id"] and len(p["sent_us"]) == 2
                delays = [t - due - j * 50000 for j, t in enumerate(p["sent_us"])]
                print(
                    json.dumps(
                        {
                            "s": i,
                            "at_us": now(),
                            "margin": margin,
                            "delays": delays,
                            "request_id": req["request_id"],
                            "due_us": due,
                            "sent_us": p["sent_us"],
                            "observation_id": image["observation_id"],
                            "image_us": image["at_us"],
                            "observe_us": observe_end - observe_start,
                            **usage(proc),
                        }
                    ),
                    file=f,
                    flush=True,
                )
        result["end_us"] = now()
        status = post(port, "status")
        result["recording_errors"] = status["recording_errors"]
        assert not status["recording_errors"]
        result["completed"] = True
    finally:
        try:
            stop(proc)
        finally:
            result.update(exit_code=proc.poll(), stopped_us=now())
            save_run(root, result)


if __name__ == "__main__":
    run(sys.argv[1], pathlib.Path(sys.argv[2]), int(sys.argv[3]))
