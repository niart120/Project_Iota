"""展開版の OpenAPI と Python MCP SDK を模擬機器で照合する。"""

import asyncio
import base64
import http.client
import json
import sys
import tempfile
from pathlib import Path

from jsonschema import Draft202012Validator
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from openapi_spec_validator import validate
from referencing import Registry
from referencing.jsonschema import DRAFT202012

from client_runtime import launch, now, post, stop

if not __debug__:
    sys.exit("Run without -O to enable result checks.")
if len(sys.argv) != 2:
    sys.exit("Usage: contract.py <extracted iota binary>")
exe = Path(sys.argv[1]).resolve(strict=True)
spec = json.loads((exe.parent / "docs/openapi.json").read_text(encoding="utf8"))
validate(spec)
schemas = Draft202012Validator(spec)
refs = Registry().resolver_with_root(DRAFT202012.create_resource(spec))
seen = set()


def resolve(node):
    # Header and Response references live outside JSON Schema.
    return refs.lookup(node["$ref"]).contents if "$ref" in node else node


def request_schema(operation):
    body = resolve(operation["requestBody"])
    return schemas.evolve(schema=body["content"]["application/json"]["schema"])


def check_examples():
    def check_content(body, status=None):
        for mime, media in resolve(body).get("content", {}).items():
            validator = schemas.evolve(schema=media["schema"])
            values = [resolve(e)["value"] for e in media.get("examples", {}).values()]
            if "example" in media:
                values.append(media["example"])
            if mime == "application/json" and status in (None, "200"):
                assert values, ("missing JSON example", media["schema"])
            for value in values:
                validator.validate(value)
                if status is not None and isinstance(value, dict):
                    validator.validate(dict(value, future_info={"revision": 2}))
            if status not in (None, "200", "default"):
                assert values, status
                assert all(v["status"] == int(status) for v in values), status
                for key, example in media["examples"].items():
                    value = resolve(example)["value"]
                    assert value["code"] == key and value["type"] == f"urn:iota:{key}"
                unknown = dict(values[0], code="future", type="urn:iota:future")
                validator.validate(unknown)
                assert not validator.is_valid(dict(unknown, code=""))
                assert not validator.is_valid(dict(unknown, status=200))
            if status not in (None, "200"):
                assert media["schema"] == {"$ref": "#/components/schemas/Problem"}

    for methods in spec["paths"].values():
        for operation in methods.values():
            check_content(operation.get("requestBody", {}))
            for status, response in operation["responses"].items():
                check_content(response, status)
    for response in spec["components"].get("responses", {}).values():
        check_content(response)


def request(op, data=None, expected=200):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=6)
    path = "/" + op.split("?")[0]
    args = {} if data is None else data
    method = "get" if path.endswith("/stream") else "post"
    definition = spec["paths"][path][method]
    headers = {"Content-Type": "application/json"}
    client.request(
        method.upper(),
        "/api/v1/" + op,
        json.dumps(args) if method == "post" else None,
        headers,
    )
    response = client.getresponse()
    unavailable = path == "/video/stream" and expected == 200 and response.status == 503
    if unavailable:
        expected = 503
        seen.add(path)
    assert response.status == expected, (op, response.status, response.read(300))
    success = expected == 200
    contract = resolve(definition["responses"][str(response.status)])
    if success:
        seen.add(path)
        if method == "post":
            request_schema(definition).validate(args)
    for k, header in contract.get("headers", {}).items():
        rule = resolve(header)
        value = response.getheader(k)
        assert rule["required"] and value is not None, k
        schemas.evolve(schema=rule["schema"]).validate(
            value if k == "X-Iota-Generation" else int(value)
        )
    mime = response.getheader("Content-Type")
    schema = contract["content"][mime]["schema"]
    if success and method == "get":
        if path == "/video/stream":
            assert response.read(8)[4:] == b"ftyp"
        else:
            assert len(response.read(512)) == 512
        client.close()
        return
    data = response.read()
    client.close()
    if "json" in mime:
        result = json.loads(data)
        schemas.evolve(schema=schema).validate(result)
        if unavailable:
            assert result["code"] == "device_error"
        if not success:
            assert result["status"] == response.status
            assert result["type"] == "urn:iota:" + result["code"]
            assert result["code"] in contract["content"][mime]["examples"]
        return result
    return data, response


def check_serial(connect):
    # Test both published schemas against the supported settings. No port is opened.
    http = request_schema(spec["paths"]["/input/connect"]["post"])
    mcp = Draft202012Validator(connect.input_schema)
    resolved = http.evolve(schema=spec["components"]["schemas"]["InputTarget"])
    for schema, mock in [
        (http, {"device": "mock"}),
        (resolved, {"device": "mock"}),
        (mcp, {"kind": "input", "device": "mock"}),
    ]:
        schema.validate(mock)
        for port in ["/dev/ttyUSB0", "/dev/ttyACM12", "/dev/serial/by-id/usb-iota", "/dev/serial/by-path/pci-0:1.0"]:
            serial = {"port": port, "protocol": "3ds", "baud_rate": 115200}
            if schema is mcp:
                serial["kind"] = "input"
            schema.validate(serial)
        for port in ["COM01", "COM1\n", "COM1:9600", "/dev/ttyS0", "/dev/ttyUSB0\n", "/dev/serial/by-id/..", "/dev/serial/by-path/a/b"]:
            serial = {"port": port, "protocol": "3ds"}
            if schema is mcp:
                serial["kind"] = "input"
            assert not schema.is_valid(serial), serial
        for extra in [{"baud_rate": 9600}, {"port": "COM1"}, {"protocol": "ch552"}]:
            assert not schema.is_valid({**mock, **extra})
    for kind in ["video", "audio"]:
        mcp.validate({"kind": kind, "device": "mock"})
        assert not mcp.is_valid({"kind": kind, "port": "COM1", "protocol": "ch552"})
        assert not mcp.is_valid({"kind": kind, "device": "mock", "baud_rate": 9600})
    rates = {
        "ch552": (9600,),
        "3ds": (9600, 19200, 57600, 115200),
        "pokecon": (9600, 19200, 38400, 57600, 115200),
    }
    for protocol, allowed in rates.items():
        for n in [0, 1, 65535, 65536]:
            for rate in [None, 9600, 19200, 38400, 57600, 115200]:
                target = {"port": f"COM{n}", "protocol": protocol}
                if rate is not None:
                    target["baud_rate"] = rate
                expected = 1 <= n <= 65535 and (rate is None or rate in allowed)
                assert resolved.is_valid(target) == (expected and rate is not None), (
                    target
                )
                for schema, args in [(http, target), (mcp, dict(target, kind="input"))]:
                    assert schema.is_valid(args) == expected, args
                    assert not schema.is_valid(dict(args, device="mock")), args


def check_arguments(catalog):
    # Validate representative values, not schema text or component names.
    tools = {t.name: Draft202012Validator(t.input_schema) for t in catalog}
    paths = spec["paths"]
    for op, base in [
        ("act", {"commands": [{"replace": {}}]}),
        ("dispatch", {"commands": [{"replace": {}}]}),
        ("poll", {"request_id": "x"}),
        ("cancel", {"request_id": "x"}),
        ("stop", {}),
        ("cancel_all", {}),
    ]:
        name = "act_and_observe" if op == "act" else op
        http = request_schema(paths["/input/" + op]["post"])
        for validator in (http, tools[name]):
            validator.validate(base)
            validator.validate(dict(base, instance_id="boot"))
            for bad in ["", None, 1, False, {}, []]:
                assert not validator.is_valid(dict(base, instance_id=bad))
    for op, name, valid, invalid in [
        (
            "video/observe",
            "observe",
            {"after_us": 0, "max_width": 1},
            [
                {"max_width": 0},
                {"max_width": None},
                {"after_us": -1},
                {"wait_us": 2**63},
            ],
        ),
        (
            "input/poll",
            "poll",
            {"request_id": "x", "wait_us": 0},
            [{"request_id": "x", "wait_us": None}, {"request_id": ""}, {}],
        ),
        ("input/stop", "stop", {}, [{"extra": True}]),
    ]:
        for validator in [request_schema(paths["/" + op]["post"]), tools[name]]:
            validator.validate(valid)
            for case in [*invalid, None, []]:
                assert not validator.is_valid(case), (op, case)
    video = request_schema(paths["/video/connect"]["post"])
    connect = tools["connect_device"]
    for mode in ({"format":"YUYV"}, {"width":1920, "height":1080}, {"fps":{"numerator":60000,"denominator":1001}}):
        arg = {"device":"camera:test","mode":mode}
        video.validate(arg)
        connect.validate(dict(arg, kind="video"))
        assert not connect.is_valid(dict(arg, kind="audio"))
        assert not connect.is_valid(dict(arg, kind="input"))
    for bad in ({"width":0},{"height":None},{"fps":{"numerator":60,"denominator":0}},{"fps":60}):
        arg = {"device":"camera:test","mode":bad}
        assert not video.is_valid(arg)
        assert not connect.is_valid(dict(arg, kind="video"))
    observe = request_schema(paths["/video/observe"]["post"])
    observe.validate({"format": "raw"})
    assert not observe.is_valid({"format": {"raw": None}})
    assert not tools["observe"].is_valid({"format": "raw"})
    assert not tools["disconnect_device"].is_valid({"kind": {"input": None}})
    act = tools["act_and_observe"]
    plain = [
        tools["dispatch"],
        request_schema(paths["/input/act"]["post"]),
        request_schema(paths["/input/dispatch"]["post"]),
    ]
    for validator in [act, *plain]:
        validator.validate(
            {
                "start_us": 0,
                "commands": [
                    {"patch": {"press": ["A"], "release": ["B"], "touch": [319, 239]}},
                    {"offset_us": 1, "replace": {"buttons": ["Y"], "touch": []}},
                ],
            }
        )
        validator.validate({"commands": [{"at_us": 0, "replace": {}}]})
        for row in [
            {},
            {"patch": {"press": ["A"]}, "holdd_us": 10},
            {"patch": {"press": ["A"], "future_info": 1}},
            {"replace": {"buttons": ["A"], "future_info": 1}},
            {"patch": {}},
            {"patch": {"press": []}},
            {"patch": {"release": []}},
            {"replace": {}, "at_us": 0, "offset_us": 0},
            {"patch": {"press": ["A"]}, "replace": {}},
            {"patch": {"press": ["A", "A"]}},
            {"replace": {"buttons": ["A", "A"]}},
            {"patch": {"press": ["NO"]}},
            {"patch": {"touch": [320, 239]}},
            {"replace": {"touch": [319, 240]}},
            {"patch": {"left": [101, 0]}},
            {"replace": {"dpad": None}},
            {"patch": {"press": ["A"]}, "hold_us": 0},
            {"replace": {}, "at_us": -1},
            {"replace": {}, "offset_us": 2**63},
            {"mode": "replace"},
            {"buttons": {"A": True}},
        ]:
            assert not validator.is_valid({"commands": [row]}), row
        for case in [None, [], {"commands": []}]:
            assert not validator.is_valid(case), case
        for extra in [{"at_us": 0}, {"delay_us": 1}, {"start_us": None}]:
            assert not validator.is_valid({"commands": [{"replace": {}}], **extra})
    capture = {
        "commands": [{"replace": {}, "offset_us": 1}],
        "capture_offsets_us": [0],
    }
    for tool, base in [(act, capture), (tools["poll"], {"request_id": "x"})]:
        tool.validate(dict(base, max_width=1, max_height=2**32 - 1))
        for extra in [{"max_width": None}, {"max_height": 0}, {"after_us": 0}]:
            assert not tool.is_valid({**base, **extra})
    act.validate(capture)
    for offsets in [[-1], [0, 0], [2**63], [None]]:
        assert not act.is_valid(dict(capture, capture_offsets_us=offsets))
    assert all(not validator.is_valid(capture) for validator in plain)


def check_status_extensions(status):
    # 診断情報は状態の外側に追加できる。state はそのまま replace に渡せる。
    body = spec["paths"]["/status"]["post"]["responses"]["200"]["content"]
    validator = schemas.evolve(schema=body["application/json"]["schema"])
    device = status["input"]
    assert device["target"] == {"device": "mock"}
    state = device["state"]
    validator.validate(
        dict(
            status,
            future_info={"revision": 2},
            limits=dict(status["limits"], future_limit=100),
            input=dict(device, last_updated_us=1),
        )
    )
    assert not validator.is_valid(
        dict(status, input=dict(device, state=dict(state, last_updated_us=1)))
    )
    assert not validator.is_valid(dict(status, input=dict(device, status=None)))
    assert not validator.is_valid(dict(status, recording_errors={"future": 42}))


async def check_problem(c):
    # クライアントが HTTP と MCP の両方で同じ入力箇所を特定できること。
    bad = {"commands": [{"replace": {}}, {"patch": {"press": [42]}}]}
    problem = request("input/dispatch", bad, 400)
    result = await c.call_tool("dispatch", bad)
    assert result.is_error
    error = json.loads(result.content[0].text)
    assert problem["code"] == error["code"] == "invalid_argument"
    assert problem["pointer"] == error["pointer"] == "/commands/1/patch/press/0"


def check_device_outputs(outputs):
    # 実機列挙を行わず、空の一覧や切断状態でも系統を判別できることを確認する。
    listing = outputs["list_devices"]
    for kind in ["input", "video", "audio"]:
        info = {"mock_available": True} if kind == "input" else {"warnings": []}
        listing.validate(dict(info, kind=kind, devices=[]))
        assert not listing.is_valid(dict(info, devices=[]))
    assert not listing.is_valid(
        {"kind": "video", "devices": [], "mock_available": True}
    )
    for schema in [outputs["connect_device"], outputs["disconnect_device"]]:
        off = {"status": "disconnected", "device": None, "error": None, "format": None}
        assert not schema.is_valid(off)
        assert not schema.is_valid(dict(off, kind="input"))
        for kind in ["video", "audio"]:
            schema.validate(dict(off, kind=kind, future_info=1))


async def tools():
    async with (
        streamable_http_client(f"http://127.0.0.1:{port}/mcp") as (
            read,
            write,
            *_,
        ),
        ClientSession(read, write) as c,
    ):
        init = await c.initialize()
        assert init.server_info.name == "iota"
        catalog = (await c.list_tools()).tools
        names = [tool.name for tool in catalog]
        assert set(names) == {
            "clock",
            "status",
            "observe",
            "act_and_observe",
            "dispatch",
            "poll",
            "cancel",
            "cancel_all",
            "stop",
            "list_devices",
            "list_video_modes",
            "connect_device",
            "disconnect_device",
        }
        for tool in catalog:
            Draft202012Validator.check_schema(tool.input_schema)
            if tool.output_schema:
                Draft202012Validator.check_schema(tool.output_schema)
        check_arguments(catalog)
        check_serial(next(t for t in catalog if t.name == "connect_device"))
        await check_problem(c)
        outputs = {
            t.name: Draft202012Validator(t.output_schema)
            for t in catalog
            if t.output_schema
        }
        assert set(outputs) == set(names) - {"observe", "act_and_observe"}
        check_device_outputs(outputs)
        for name in ["clock", "cancel_all", "stop"]:
            result = await c.call_tool(name, {})
            assert not result.is_error and result.structured_content
            outputs[name].validate(dict(result.structured_content, future_info=1))
            assert not outputs[name].is_valid({"future_info": 1})
        status = await c.call_tool("status", {})
        assert status.structured_content["input"]["status"] == "connected"
        assert status.structured_content["limits"]["max_captures"] == 3
        assert status.structured_content["mcp"] == {
            "default_max_width": 640,
            "default_max_height": 480,
        }
        fresh = await c.call_tool("observe", {"wait_us": 1_000_000})
        frame = fresh.meta["captures"][0]["image"]
        assert frame["at_us"] > frame["requested_us"]
        # draft 2020-12 の prefixItems で X/Y の上限を別々に検査する。
        for touch, valid in [
            ([319, 239], True),
            ([320, 239], False),
            ([319, 240], False),
        ]:
            device = status.structured_content["input"]
            state = dict(device["state"], touch=touch)
            data = dict(status.structured_content, input=dict(device, state=state))
            assert outputs["status"].is_valid(data) == valid
        print(init.protocol_version, len(names), "tools")
        shot = await c.call_tool("observe", {"max_width": 80})
        assert (
            len(shot.content) == 1 and shot.meta["captures"][0]["image"]["width"] == 80
        )
        assert shot.structured_content is None
        assert shot.meta["captures"][0]["slot"] == "latest"
        assert base64.b64decode(shot.content[0].data).startswith(b"\x89PNG")
        act = {"commands": [{"patch": {"press": ["A"]}, "hold_us": 20000}]}
        result = await c.call_tool("act_and_observe", act)
        assert result.structured_content is None
        assert len(result.content) == 1 and len(result.meta["sent_us"]) == 2
        for offsets in [[0, 19999], [19999]]:
            result = await c.call_tool(
                "act_and_observe", dict(act, capture_offsets_us=offsets)
            )
            assert (
                not result.is_error and len(result.meta["captures"]) == len(offsets) + 1
            ), result.meta
            assert [v["slot"] for v in result.structured_content["captures"]] == [
                *offsets,
                "final",
            ]
            for field in ["observation_id", "requested_us", "at_us"]:
                values = [v["image"][field] for v in result.meta["captures"]]
                assert values == sorted(values), (field, values)
        for offsets in [[1, 1], [20000], [1, 2, 3]]:
            result = await c.call_tool(
                "act_and_observe", dict(act, capture_offsets_us=offsets)
            )
            assert result.is_error
        r = await c.call_tool("dispatch", dict(act, start_us=now() + 60_000_000))
        outputs["dispatch"].validate(dict(r.structured_content, accepted_us=1))
        assert not outputs["dispatch"].is_valid(dict(r.structured_content, start_us=-1))
        key = {"request_id": json.loads(r.content[0].text)["request_id"]}
        progress = await c.call_tool("poll", key)
        assert progress.structured_content["input"]["status"] == "pending"
        assert progress.structured_content["captures"] == [
            {"slot": "latest", "ok": True}
        ]
        summary = progress.structured_content
        outputs["poll"].validate(summary)
        assert json.loads(progress.content[0].text) == summary
        for slots in [
            [],
            [{"slot": "final", "ok": True}],
            [{"slot": "latest", "ok": False}],
            summary["captures"] * 2,
        ]:
            assert not outputs["poll"].is_valid(dict(summary, captures=slots))
        assert progress.meta["captures"][0]["slot"] == "latest"
        assert json.loads(progress.content[1].text) == {"capture": "latest"}
        cancelled = await c.call_tool("cancel", key)
        assert (
            cancelled.meta["sent_us"] == []
            and "sent_us" not in cancelled.content[0].text
        )
        await c.call_tool("disconnect_device", {"kind": "video"})
        missing = await c.call_tool("poll", key)
        assert not missing.is_error
        outputs["poll"].validate(missing.structured_content)
        report = missing.structured_content["input"]
        assert report == cancelled.structured_content
        assert (
            report["status"] == "cancelled"
            and report["request_id"] == key["request_id"]
        )
        outputs["cancel"].validate(report)
        assert not outputs["cancel"].is_valid(dict(report, request_id=""))
        slot = missing.structured_content["captures"][0]
        assert slot["ok"] is False and slot["error"]["code"] == "disconnected"
        assert not outputs["poll"].is_valid(
            dict(summary, captures=[dict(slot, ok=True)])
        )
        assert missing.meta["captures"] == []
        # 未知の入力終了理由と撮影エラーを同時に返した場合も結果を読める。
        future_report = dict(report, reason=dict(report["reason"], code="future"))
        future_slot = dict(
            slot, error=dict(slot["error"], code="future", type="urn:iota:future")
        )
        future = dict(
            missing.structured_content, input=future_report, captures=[future_slot]
        )
        outputs["cancel"].validate(future_report)
        outputs["poll"].validate(future)
        await c.validate_tool_result(
            "poll", missing.model_copy(update={"structured_content": future})
        )
        assert not outputs["cancel"].is_valid(dict(report, status="future"))
        assert not outputs["cancel"].is_valid(
            dict(report, reason=dict(report["reason"], code=""))
        )
        assert not outputs["poll"].is_valid(
            dict(future, captures=[dict(slot, error=dict(slot["error"], code=""))])
        )
        r = await c.call_tool("act_and_observe", dict(act, capture_offsets_us=[0]))
        assert (
            not r.is_error
            and len(r.meta["sent_us"]) == 2
            and len(r.structured_content["captures"]) == 2
        )
        assert json.loads(r.content[0].text)["input"]["status"] == "completed"
        assert all(not v["ok"] for v in r.structured_content["captures"])
        result = await c.call_tool(
            "connect_device", {"kind": "video", "device": "mock"}
        )
        assert result.structured_content["status"] == "connected"
        assert not (await c.call_tool("stop", {})).is_error


def check_http():
    check_status_extensions(request("status"))
    request("video/modes", {"device":"mock"}, 400)
    request("video/connect", {"device":"mock","mode":{"width":640}}, 400)
    for kind in ["video", "audio", "input"]:
        request(kind + "/status")
        request(kind + "/connect", {"device": "mock"}, 409)
        if kind != "input":
            generation = request(kind + "/format")["generation"]
            request(kind + "/stream?generation=" + generation)
        request(kind + "/disconnect")
        request(kind + "/connect", {"device": "mock"})
        if kind != "input":
            request(kind + "/stream?generation=" + generation, expected=409)

    request("video/observe", {"format": "raw", "after_us": request("clock")["now_us"]})
    request("video/observe", {"after_us": 2**63 - 1, "wait_us": 0}, 409)
    request("video/observe", {"max_width": 128})
    command = {"commands": [{"replace": {}}]}
    receipt = request("input/dispatch", dict(command, start_us=now() + 60_000_000))
    key = {"request_id": receipt["request_id"]}
    request("input/poll", key)
    request("input/cancel", key)
    request("input/cancel_all")
    request("input/stop")
    request("input/act", command)
    # 実機の列挙と形式取得は capture_check で成功応答を検査する。
    assert set(spec["paths"]) - {"/video/list", "/audio/list", "/input/list", "/video/modes"} == seen
    print(len(seen), "HTTP paths")


def check_restart(root, previous):
    # 同じポートに別プロセスを起動。旧起動の操作が送信・記録・撮影を増やさないことも照合する。
    proc, _ = launch(
        exe,
        root,
        'input="mock"\nvideo="mock"\nmock_width=32\nmock_height=24\n'
        '[log]\npath="restart"\nlevel="off"\nrequest=true\nexecution=true\nobservation=true\n',
        port=port,
    )
    try:
        current = request("status")["instance_id"]
        assert current != previous
        stale = {"instance_id": previous}
        press = {"commands": [{"replace": {"buttons": ["A"]}}]}
        held = request("input/act", dict(press, instance_id=current))
        assert held["instance_id"] == current
        assert request("input/stop", stale, 409)["code"] == "instance_mismatch"
        job = request("input/dispatch", dict(press, start_us=2**63 - 1))
        assert job["instance_id"] == current
        key = {"request_id": job["request_id"]}
        for op, args in [
            ("act", {"commands": [{"replace": {}}]}),
            ("dispatch", dict(press, start_us=2**63 - 1)),
            ("poll", dict(key, wait_us=30_000_000)),
            ("cancel", key),
            ("cancel_all", {}),
            ("stop", {}),
        ]:
            args = args | stale
            problem = request("input/" + op, args, 409)
            assert problem["code"] == "instance_mismatch"
            name = "act_and_observe" if op == "act" else op
            result = post(
                port,
                "mcp",
                {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": name, "arguments": args},
                },
            )["result"]
            assert result["isError"]
            assert json.loads(result["content"][0]["text"]) == problem
        state = request("input/status")
        assert state["state"]["buttons"] == ["A"] and state["pending_commands"] == 1
        assert request("input/poll", key)["status"] == "pending"
        assert request("input/stop", {"instance_id": current})["cancelled"] == 1
    finally:
        stop(proc)
    (events,) = (root / "restart").glob("*/events.jsonl")
    with events.open(encoding="utf8") as lines:
        data = [json.loads(line)["data"] for line in lines]
    assert not any(e["kind"] == "observation" for e in data)
    assert sum(e["kind"] == "request" for e in data) == 2
    reasons = [e["value"].get("reason") for e in data if e["kind"] == "execution"]
    assert reasons == ["connect", None, "stop", "shutdown"], reasons
    print("Same-port restart OK")


if __name__ == "__main__":
    check_examples()
    with tempfile.TemporaryDirectory(dir="target") as d:
        proc, port = launch(
            exe,
            Path(d),
            'input="mock"\nvideo="mock"\naudio="mock"\n'
            "mock_width=320\nmock_height=180\nmax_pending=2\nmax_captures=3\n",
        )
        try:
            check_http()
            asyncio.run(tools())
            previous = request("status")["instance_id"]
        finally:
            stop(proc)
        check_restart(Path(d), previous)
