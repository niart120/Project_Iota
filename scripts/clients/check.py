"""生成した HTTP クライアントと TypeScript の MCP SDK でモックを操作する。"""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

source = Path(__file__).resolve().parent
sys.path.insert(0, str(source.parent))
from client_runtime import launch, marker, stop


def check_unknown_codes():
    """生成クライアントの HTTP 応答処理に将来のコードを渡す。"""
    import httpx2
    from iota_client import models as m
    from iota_client.api.input_ import input_act
    from iota_client.client import Client

    def parse(status, body):
        transport = httpx2.MockTransport(lambda _: httpx2.Response(status, json=body))
        with httpx2.Client(base_url="http://localhost", transport=transport) as mock:
            client = Client(base_url="http://localhost").set_httpx_client(mock)
            seq = m.Sequence(commands=[m.ReplaceRow(replace=m.Full())])
            return input_act.sync_detailed(client=client, body=seq).parsed

    # 422 は操作別の一覧にないため default を通る。
    for status in (400, 409, 503, 422):
        body = {
            "status": status,
            "code": "future",
            "type": "urn:iota:future",
            "title": "未知の問題",
            "detail": "説明",
            "pointer": "/commands",
            "extra": 1,
        }
        problem = parse(status, body)
        assert isinstance(problem, m.Problem) and problem.code == "future"
        assert problem.to_dict() == body

    report = {
        "instance_id": "boot",
        "request_id": "job",
        "start_us": 5,
        "status": "failed",
        "total": 2,
        "sent": 1,
        "sent_us": [7],
        "reason": {"code": "future", "detail": "説明"},
    }
    result = parse(200, report)
    assert result.reason.code == "future" and result.to_dict() == report
    try:
        parse(200, dict(report, status="future"))
    except ValueError:
        pass
    else:
        raise AssertionError("入力状態に未知の値を受理した")


def check_media(client):
    from iota_client import models as m
    from iota_client.api.audio import audio_format
    from iota_client.api.video import video_format, video_observe

    video = video_format.sync(client=client, body=m.Empty())
    audio = audio_format.sync(client=client, body=m.Empty())
    frame_size = video.width * video.height * 3
    for fmt in (m.ImageFormat.PNG, m.ImageFormat.RAW):
        shot = video_observe.sync_detailed(
            client=client, body=m.Observe(format_=fmt, after_us=0)
        )
        assert shot.status_code == 200
        assert shot.headers["X-Iota-Generation"] == video.generation
        assert int(shot.headers["X-Iota-Width"]) == video.width
        assert int(shot.headers["X-Iota-Height"]) == video.height
        assert shot.parsed.payload.read() == shot.content
        if fmt == m.ImageFormat.PNG:
            assert shot.headers["Content-Type"] == "image/png"
            assert shot.content.startswith(b"\x89PNG\r\n\x1a\n")
        else:
            assert shot.headers["Content-Type"] == "application/octet-stream"
            assert len(shot.content) == frame_size
            assert marker("video", shot.content)[1] == int(shot.headers["X-Iota-At-Us"])
    err = video_observe.sync_detailed(client=client, body=m.Observe(max_width=0))
    assert err.status_code == 400 and err.parsed.code == "invalid_argument"

    # 生成 API は本文を最後まで読む。連続配信だけ下層の HTTP クライアントを使う。
    http = client.get_httpx_client()
    for kind, info, size in (
        ("video", video, 0),
        ("audio", audio, 480 * audio.channels * 2),
    ):
        path = f"/{kind}/stream"
        with http.stream(
            "GET", path, params={"generation": info.generation}, timeout=5
        ) as r:
            if kind == "video" and r.status_code == 503:
                r.read()
                assert m.Problem.from_dict(r.json()).code == "device_error"
            else:
                assert r.status_code == 200
                assert r.headers["X-Iota-Generation"] == info.generation
                if kind == "video":
                    assert r.headers["Content-Type"] == "video/mp4"
                    assert next(r.iter_bytes(chunk_size=8))[4:] == b"ftyp"
                else:
                    assert r.headers["Content-Type"] == "application/octet-stream"
                    blocks = r.iter_bytes(chunk_size=size)
                    first, second = next(blocks), next(blocks)
                    assert len(first) == len(second) == size
                    assert marker(kind, first)[0] < marker(kind, second)[0]
        with http.stream("GET", path, params={"generation": "stale"}, timeout=5) as r:
            assert r.status_code == 409
            r.read()
            assert m.Problem.from_dict(r.json()).code == "format_changed"


def check_python(url):
    from iota_client import models as m
    from iota_client.api.input_ import (
        input_act,
        input_connect,
        input_disconnect,
        input_dispatch,
        input_poll,
        input_status,
        input_stop,
    )
    from iota_client.api.server import clock, status as server_status
    from iota_client.client import Client

    # 新版が応答に補足項目を追加した場合も、既存の受付情報を取得できる。
    extended = {
        "instance_id": "boot",
        "request_id": "job-1",
        "start_us": 500,
        "accepted_us": 400,
    }
    receipt = m.Receipt.from_dict(extended)
    assert (receipt.request_id, receipt.start_us) == ("job-1", 500)
    assert receipt.to_dict() == extended

    with Client(base_url=url) as client:
        check_media(client)

        def call(endpoint, body):
            result = endpoint.sync_detailed(client=client, body=body)
            assert result.status_code == 200, result.content
            return result.parsed

        assert call(input_disconnect, m.Empty()).status.value == "disconnected"
        connection = call(input_connect, m.MockInput(device="mock"))
        assert connection.status.value == "connected"
        assert connection.target.to_dict() == {"device": "mock"}
        # シリアル接続は応答を合成して変換だけを確認する。実機には送らない。
        for protocol, speed, model in [
            ("ch552", 9600, m.Ch552Input),
            ("3ds", 9600, m.ThreeDsInput),
            ("pokecon", 38400, m.PokeConInput),
        ]:
            serial = {"protocol": protocol, "port": "COM1", "baud_rate": speed}
            simulated = m.InputStatus.from_dict(
                dict(connection.to_dict(), target=serial)
            )
            assert model.from_dict(simulated.target.to_dict()).to_dict() == serial
        instance = call(server_status, m.Empty()).instance_id
        start = call(clock, m.Empty()).now_us + 20_000
        relative = m.Sequence(
            instance_id=instance,
            start_us=start,
            commands=[
                m.ReplaceRow(replace=m.Full(buttons=[m.Button.X]), hold_us=30_000),
                m.PatchRow(patch=m.Patch(press=[m.Button.L]), offset_us=10_000),
            ],
        )
        absolute = m.Sequence(
            commands=[
                m.PatchRow(patch=m.Patch(press=[m.Button.L]), at_us=start + 10_000),
                m.ReplaceRow(
                    replace=m.Full(buttons=[m.Button.X]), at_us=start, hold_us=30_000
                ),
            ]
        )
        for body in (relative, absolute):
            assert m.Sequence.from_dict(body.to_dict()) == body
            job = call(input_dispatch, body)
            assert job.instance_id == instance
            assert job.start_us == start
            result = call(
                input_poll,
                m.Poll(
                    instance_id=job.instance_id,
                    request_id=job.request_id,
                    wait_us=2_000_000,
                ),
            )
            assert result.instance_id == instance
            assert result.start_us == job.start_us
            assert result.status.value == "completed" and result.sent == 3
            assert result.sent_us[2] >= start + 30_000
            status = call(input_status, m.Empty())
            extended_status = dict(status.to_dict(), last_updated_us=1)
            state = m.InputStatus.from_dict(extended_status).state
            assert state == status.state
            assert state.buttons == [m.Button.L]
            replay = m.ReplaceRow(replace=m.Full.from_dict(state.to_dict()))
            assert call(input_act, m.Sequence(commands=[replay])).sent == 1
            stopped = call(input_stop, m.InputGuard(instance_id=instance))
            assert stopped.instance_id == instance

        bad = m.Sequence(commands=[m.PatchRow(patch=m.Patch(left=[101, 0]))])
        err = input_act.sync_detailed(client=client, body=bad)
        assert err.status_code == 400 and isinstance(err.parsed, m.Problem)
        assert err.parsed.code == "invalid_argument"
        assert err.parsed.pointer == "/commands/0/patch/left/0"
        assert call(input_disconnect, m.Empty()).status.value == "disconnected"
        reconnect = m.MockInput.from_dict(connection.target.to_dict())
        assert call(input_connect, reconnect).status.value == "connected"
        assert call(input_disconnect, m.Empty()).status.value == "disconnected"
        print("Python OK")


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(dir="target/clients") as directory:
        work = Path(directory).resolve()
        sys.path.insert(0, str(work))
        for file in ("generate.mjs", "check.mts", "mcp.mts"):
            shutil.copy(source / file, work)
        shutil.copy(exe.parent / "docs/openapi.json", work)
        subprocess.run(
            [
                "openapi-python-client",
                "generate",
                "--meta",
                "none",
                "--fail-on-warning",
                "--config",
                str(source / "openapi-python.json"),
                "--path",
                "openapi.json",
                "--output-path",
                "iota_client",
            ],
            cwd=work,
            check=True,
        )
        models = (work / "iota_client/models").glob("*.py")
        print(
            "Python models:", sum(p.name != "__init__.py" for p in models), flush=True
        )
        check_unknown_codes()
        subprocess.run(["node", "generate.mjs"], cwd=work, check=True)
        subprocess.run(
            [
                "node",
                "../node_modules/typescript/bin/tsc",
                "--strict",
                "--noEmit",
                "--target",
                "es2022",
                "--module",
                "nodenext",
                "check.mts",
                "mcp.mts",
            ],
            cwd=work,
            check=True,
        )

        config = 'input="mock"\nvideo="mock"\naudio="mock"\nmock_width=320\nmock_height=180\n[log]\nlevel="off"\n'
        proc, port = launch(str(exe), work, config)
        try:
            url = f"http://127.0.0.1:{port}/api/v1"
            check_python(url)
            subprocess.run(["node", "check.mts", url], cwd=work, timeout=15, check=True)
            subprocess.run(["node", "mcp.mts", url], cwd=work, timeout=20, check=True)
        finally:
            stop(proc)


if __name__ == "__main__":
    main()
