"""Capture-only acceptance. Never open a serial port or store media."""

import argparse
import base64
import hashlib
import http.client
import json
import platform
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import urlencode

from client_runtime import launch, now, post, stop


class Incomplete(Exception):
    pass


def tool(port, name, args):
    response = post(
        port,
        "mcp",
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": args},
        },
    )
    assert "result" in response, response.get("error")
    result = response["result"]
    assert not result.get("isError"), name
    return result


def select(items, device):
    if not device or device == "mock" or sum(v["device"] == device for v in items) != 1:
        raise Incomplete(f"Expected one real device for {device!r}")
    return device


def agree(kind, http, mcp):
    key = "port" if kind == "input" else "device"

    def entries(r):
        return sorted(v[key] for v in r["devices"])

    return (
        mcp["kind"] == kind
        and entries(http) == entries(mcp)
        and (
            http["mock_available"] == mcp["mock_available"]
            if kind == "input"
            else sorted(http["warnings"]) == sorted(mcp["warnings"])
        )
    )


def disconnected(status):
    assert status["status"] == "disconnected" and all(
        status[k] is None for k in ("device", "format", "error")
    ), status


def check_format(kind, fmt, generations):
    assert fmt["generation"] and fmt["generation"] not in generations, fmt
    if kind == "video":
        assert (
            fmt["pixel_format"] == "bgr24"
            and fmt["codec"] in ("h264", "h265") and fmt["bitrate_bps"] > 0
            and min(fmt["width"], fmt["height"], fmt["fps"]) > 0
        )
        return None
    assert min(fmt["channels"], fmt["rate"]) > 0
    width = {"u8": 1, "s16le": 2, "s24le": 3, "s32le": 4, "f32le": 4, "f64le": 8}[
        fmt["sample"]
    ]
    return width * fmt["channels"] * 1024


@contextmanager
def stream(port, kind, generation):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=8)
    query = urlencode({"generation": generation})
    try:
        conn.request("GET", f"/api/v1/{kind}/stream?{query}")
        with conn.getresponse() as response:
            yield response
    finally:
        conn.close()


def read_box(response, kind):
    header = response.read(8)
    if not header:
        return False
    n = int.from_bytes(header[:4], "big")
    assert header[4:] == kind and 8 < n <= 16_777_216
    assert len(response.read(n - 8)) == n - 8
    return True


class Reader:
    # One reader per connection. Only progress crosses the thread boundary.
    def __init__(self, pool, port, kind, fmt, size):
        self.changed = threading.Condition()
        self.abort = threading.Event()
        self.count = 0
        self.fmt = fmt
        self.future = pool.submit(self.read, port, kind, size)

    def read(self, port, kind, size):
        with stream(port, kind, self.fmt["generation"]) as response:
            assert response.status == 200, response.status
            if kind == "video":
                assert response.getheader("Content-Type") == "video/mp4"
                assert read_box(response, b"ftyp") and read_box(response, b"moov")
            while not self.abort.is_set():
                if kind == "video":
                    if not read_box(response, b"moof") or not read_box(response, b"mdat"):
                        break
                elif not (data := response.read(size)):
                    break
                elif len(data) != size:
                    # PCM may end between two 1024-frame blocks.
                    assert kind == "audio" and len(data) % (size // 1024) == 0
                    assert not response.read(1)
                    break
                with self.changed:
                    self.count += 1
                    self.changed.notify()

    def progress(self):
        with self.changed:
            target = self.count + 3
            assert self.changed.wait_for(
                lambda: self.count >= target or self.future.done(), timeout=8
            ), "no stream progress"
            if self.future.done():
                self.future.result()
                raise AssertionError("premature EOF")
            return self.count


def exercise(port, devices, record, video_mode=None):
    history = {}
    readers = {}
    events = record.setdefault("events", [])

    def progress(kind):
        reader = readers[kind]
        assert post(port, kind + "/format") == reader.fmt
        count = reader.progress()
        events.append(
            {
                "kind": kind,
                "at_us": now(),
                "blocks": count,
                "generation": reader.fmt["generation"],
            }
        )

    def connect(kind):
        device = devices[kind]
        args = {"device": device}
        if kind == "video" and video_mode is not None:
            args["mode"] = video_mode
        state = post(port, kind + "/connect", args)
        assert (
            state["status"] == "connected"
            and state["device"] == device
            and state["error"] is None
        ), state
        fmt = state["format"]
        if "mode" in args:
            for field in ("width", "height"):
                if field in video_mode:
                    assert fmt[field] == video_mode[field]
            if "fps" in video_mode:
                fps = video_mode["fps"]
                assert abs(fmt["fps"] - fps["numerator"] / fps["denominator"]) < 1e-6
        generations = history.setdefault(kind, [])
        size = check_format(kind, fmt, generations)
        old = generations[-1] if generations else None
        generations.append(fmt["generation"])
        events.append({"kind": kind, "at_us": now(), "connected": fmt})
        if old:
            with stream(port, kind, old) as r:
                assert r.status == 409 and json.load(r)["code"] == "format_changed"
        readers[kind] = Reader(pool, port, kind, fmt, size)
        progress(kind)
        if kind == "video":
            result = tool(port, "observe", {"wait_us": 2_000_000})
            image = result["content"][0]
            meta = result["_meta"]["captures"][0]["image"]
            assert meta["generation"] == fmt["generation"]
            assert image["type"] == "image" and image["mimeType"] == "image/png"
            png = base64.b64decode(image["data"], validate=True)
            assert (
                png[:8] == b"\x89PNG\r\n\x1a\n"
                and int.from_bytes(png[16:20]) == meta["width"]
                and int.from_bytes(png[20:24]) == meta["height"]
            )
            events.append({"at_us": now(), "observe": meta})

    def disconnect(kind):
        assert not readers[kind].future.done(), "stream ended before disconnect"
        disconnected(post(port, kind + "/disconnect"))
        disconnected(post(port, kind + "/status"))
        readers[kind].future.result(timeout=8)
        del readers[kind]
        events.append({"at_us": now(), "disconnected": kind})

    with ThreadPoolExecutor(max_workers=2) as pool:
        try:
            for kind in devices:
                connect(kind)
                disconnect(kind)
            for first, other in [("video", "audio"), ("audio", "video")]:
                connect(first)
                connect(other)
                progress(first)
                disconnect(first)
                progress(other)
                connect(first)
                progress(other)
                disconnect(first)
                disconnect(other)
        finally:
            # End the producers before joining the readers, including after failures.
            for kind, reader in readers.items():
                reader.abort.set()
                try:
                    post(port, kind + "/disconnect")
                except (OSError, ValueError, http.client.HTTPException) as e:
                    record.setdefault("cleanup_errors", []).append(str(e))


def verify(port, record, *, mock_only=False, video=None, audio=None, video_mode=None):
    if mock_only:
        exercise(port, {"video": "mock", "audio": "mock"}, record)
        return
    listings = record["listings"] = {}
    for kind in ("input", "video", "audio"):
        http = post(port, kind + "/list")
        mcp = tool(port, "list_devices", {"kind": kind})["structuredContent"]
        entries = listings[kind] = {
            "http": http,
            "mcp": mcp,
            "agree": agree(kind, http, mcp),
        }
        print(kind, json.dumps(entries, ensure_ascii=False), flush=True)
        if not entries["agree"] or http.get("warnings"):
            record.setdefault("review", []).append(kind + " listing")
    if video is None and audio is None:
        return
    devices = {"video": video, "audio": audio}
    for kind, device in devices.items():
        listing = listings[kind]
        if listing["mcp"]["kind"] != kind:
            raise Incomplete("Incorrect kind in MCP listing")
        for protocol in ("http", "mcp"):
            select(listing[protocol]["devices"], device)
    record["selected"] = devices
    if not (
        (video.startswith("camera:") and audio.startswith("wasapi:"))
        or (video.startswith("v4l2:") and audio.startswith("alsa:"))
        or (video.startswith("ponkan:") and video == audio)
    ):
        raise Incomplete("Expected camera + WASAPI, V4L2 + ALSA or a single Ponkan")
    if not video.startswith("ponkan:"):
        query = {"device": video}
        result = post(port, "video/modes", query)
        assert result["modes"] and result == tool(port, "list_video_modes", query)["structuredContent"]
        record["modes"] = result["modes"]
    if video_mode is not None:
        record["video_mode"] = video_mode
    exercise(port, devices, record, video_mode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("out", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list-only", action="store_true")
    mode.add_argument("--mock-only", action="store_true")
    mode.add_argument("--video")
    parser.add_argument("--audio")
    parser.add_argument("--video-mode", type=json.loads, help="Generic camera input mode as JSON")
    args = parser.parse_args()
    if not __debug__ or (args.video is None) != (args.audio is None):
        parser.error("Use --video and --audio together, and run without -O.")
    if args.video_mode is not None and (not args.video or args.video.startswith("ponkan:")):
        parser.error("--video-mode requires a generic camera")
    args.out.mkdir(parents=True)
    scope = "mock" if args.mock_only else "listing" if args.list_only else "capture"
    record = {
        "scope": scope,
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "platform": platform.platform(),
        "start_us": now(),
        "verdict": "incomplete",
    }
    try:
        config = (
            'video="mock"\naudio="mock"\nmock_width=320\nmock_height=180\n'
            if args.mock_only
            else ""
        )
        proc, port = launch(args.exe, args.out, config)
        try:
            assert post(port, "input/status")["status"] == "disconnected"
            for k in ("video", "audio"):
                if args.mock_only:
                    post(port, k + "/disconnect")
                disconnected(post(port, k + "/status"))
            verify(
                port,
                record,
                mock_only=args.mock_only,
                video=args.video,
                video_mode=args.video_mode,
                audio=args.audio,
            )
            assert not post(port, "status")["recording_errors"]
        finally:
            stop(proc)
        record["verdict"] = "review_required" if record.get("review") else "passed"
    except Incomplete as e:
        record["error"] = str(e)
    except Exception as e:
        record.update(verdict="failed", error=repr(e))
        raise
    finally:
        record["end_us"] = now()
        (args.out / "capture.json").write_text(
            json.dumps(record, ensure_ascii=False, indent=2), encoding="utf8"
        )
        print(scope, record["verdict"], record.get("error", ""))
    return {"passed": 0, "incomplete": 2, "review_required": 3}[record["verdict"]]


if __name__ == "__main__":
    sys.exit(main())
