"""外部クライアント検査・機器取得試験で使う IOTA の起動と通信。"""

import http.client
import json
import os
import signal
import socket
import subprocess
import time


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


def marker(kind, buf):
    stride = 1 if kind == "video" else 2
    bits = sum((b & 1) << i for i, b in enumerate(buf[: 128 * stride : stride]))
    return bits % 2**64, bits >> 64


def launch(exe, root, config, *, stderr=None, port=0):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", port))
        port = sock.getsockname()[1]
    cfg = root / "config.toml"
    cfg.write_text(f"port={port}\n" + config)
    proc = subprocess.Popen(
        [exe, "--config", cfg],
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0,
        stderr=stderr,
    )
    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError(f"IOTA exited during startup: {proc.returncode}")
            try:
                post(port, "clock")
                return proc, port
            except OSError:
                time.sleep(0.05)
        raise TimeoutError()
    except BaseException:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        raise


def stop(proc):
    try:
        proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
        if proc.wait(15) != 0:
            raise RuntimeError(f"IOTA exited with code {proc.returncode}")
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
