"""Exercise a separately launched binary. No physical input devices."""

import asyncio
import base64
import http.client
import json
import signal
import socket
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from jsonschema import Draft202012Validator
from mcp.client.streamable_http import streamable_http_client
from openapi_spec_validator import validate
from referencing import Registry
from referencing.jsonschema import DRAFT202012
from soak import launch, marker, now, post, stop

from mcp import ClientSession

spec = json.loads(
    (Path(__file__).resolve().parents[1] / "docs/openapi.json").read_text(
        encoding="utf8"
    )
)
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
        for media in resolve(body).get("content", {}).values():
            validator = schemas.evolve(schema=media["schema"])
            values = [resolve(e)["value"] for e in media.get("examples", {}).values()]
            if "example" in media:
                values.append(media["example"])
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


def request(op, data=None, expected=200, extra=None):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=6)
    path = "/" + op.split("?")[0]
    args = {} if data is None else data
    method = "get" if path.endswith("/stream") else "post"
    definition = spec["paths"][path][method]
    headers = {"Content-Type": "application/json", **(extra or {})}
    client.request(
        method.upper(),
        "/api/v1/" + op,
        json.dumps(args) if method == "post" else None,
        headers,
    )
    response = client.getresponse()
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
        assert len(response.read(512)) == 512
        client.close()
        return
    data = response.read()
    client.close()
    if "json" in mime:
        result = json.loads(data)
        schemas.evolve(schema=schema).validate(result)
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
        for port in ["COM01", "COM1\n", "COM1:9600"]:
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


async def check_sequences(c):
    # Both entry points reject an entire batch even when the first row is valid.
    first = {"patch": {"press": ["X"]}}
    full = {"replace": {"buttons": ["A"]}}
    neutral = request("input/status")
    check_status_extensions(request("status"))
    assert neutral["state"]["buttons"] == [] and neutral["pending_commands"] == 0

    async def reject(bad, code="invalid_argument"):
        problem = request("input/dispatch", bad, 400)
        result = await c.call_tool("dispatch", bad)
        assert result.is_error, bad
        error = json.loads(result.content[0].text)
        assert problem["code"] == error["code"] == code, bad
        assert problem.get("pointer") == error.get("pointer"), bad
        assert request("input/status") == neutral
        return problem

    await reject({"commands": [first, {"patch": {"press": ["NO"]}}]})
    await reject({"commands": [first, dict(full, hold_us=1)]}, "command_limit_exceeded")
    bad_type = await reject({"commands": [first, {"patch": {"press": [42]}}]})
    assert bad_type["pointer"] == "/commands/1/patch/press/0"
    for bad in [
        {"commands": []},
        {"commands": [first, {**first, **full}]},
        {"commands": [first, {"patch": {"press": ["A"], "release": ["A"]}}]},
        {"commands": [first, {"replace": {}, "hold_us": 1}]},
        {"commands": [first, dict(full, at_us=1)]},
        {"commands": [dict(first, at_us=0), dict(full, offset_us=0)]},
        {"commands": [dict(first, at_us=1, offset_us=0)]},
        {"start_us": 2, "commands": [dict(first, at_us=1)]},
        {"commands": [dict(first, at_us=2**63 - 1, hold_us=1)]},
        {"commands": [dict(first, offset_us=2**63 - 1)]},
        {"delay_us": 1, "commands": [first]},
        {"at_us": 0, "commands": [first]},
    ]:
        await reject(bad)

    # Use past times to check chronological ordering and the implicit origin.
    absolute = {"commands": [dict(first, at_us=2), dict(full, at_us=1)]}
    receipt = request("input/dispatch", absolute)
    assert receipt["start_us"] == 1
    poll = request(
        "input/poll", {"request_id": receipt["request_id"], "wait_us": 1_000_000}
    )
    assert poll["status"] == "completed" and poll["sent"] == 2
    saved = request("input/status")["state"]
    assert set(saved["buttons"]) == {"A", "X"}
    request("input/act", {"commands": [{"replace": {}}]})
    assert request("input/status") == neutral
    replay = await c.call_tool("act_and_observe", {"commands": [{"replace": saved}]})
    assert not replay.is_error and request("input/status")["state"] == saved

    # An explicit origin can precede the first absolute input. Its automatic
    # release extends the capture interval, but the endpoint is excluded.
    args = {
        "start_us": 5,
        "commands": [dict(full, at_us=10, hold_us=10)],
        "capture_offsets_us": [0, 14],
    }
    result = await c.call_tool("act_and_observe", args)
    assert not result.is_error and len(result.meta["sent_us"]) == 2
    assert [v["slot"] for v in result.meta["captures"]] == [0, 14, "final"]
    assert request("input/status") == neutral
    rejected = await c.call_tool("act_and_observe", dict(args, capture_offsets_us=[15]))
    assert rejected.is_error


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
            "connect_device",
            "disconnect_device",
        }
        for tool in catalog:
            Draft202012Validator.check_schema(tool.input_schema)
            if tool.output_schema:
                Draft202012Validator.check_schema(tool.output_schema)
        check_arguments(catalog)
        check_serial(next(t for t in catalog if t.name == "connect_device"))
        await check_sequences(c)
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
        r = await c.call_tool("dispatch", dict(act, start_us=now() + 2_000_000))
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
        return await media_isolation(c)


async def media_isolation(c):
    """Keep one subscriber live across the other channel's disconnect and reopen."""
    press = request("input/act", {"commands": [{"patch": {"press": ["A"]}}]})
    queued = await c.call_tool(
        "dispatch", {"commands": [{"offset_us": 60_000_000, "patch": {"press": ["B"]}}]}
    )
    key = {"request_id": queued.structured_content["request_id"]}
    state = request("status")
    assert state["input"]["state"]["buttons"] == ["A"]
    assert state["input"]["pending_commands"] == 1
    generation = {k: state[k]["format"]["generation"] for k in ("video", "audio")}
    video = state["video"]["format"]
    sizes = {"video": video["width"] * video["height"] * 3, "audio": 480 * 2 * 2}
    with ExitStack() as stack:

        def subscribe(k):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            stack.callback(conn.close)
            conn.request("GET", f"/api/v1/{k}/stream?generation={generation[k]}")
            stream = stack.enter_context(conn.getresponse())
            assert stream.status == 200
            assert stream.getheader("X-Iota-Generation") == generation[k]
            first = stream.read(sizes[k])
            assert len(first) == sizes[k]
            seq, stamp = marker(k, first)
            assert 0 < stamp <= now()
            return stream, seq

        streams = {k: subscribe(k) for k in generation}
        for kind, other in [("video", "audio"), ("audio", "video")]:
            if kind == "video":
                off = await c.call_tool("disconnect_device", {"kind": kind})
                assert not off.is_error
                status = off.structured_content.copy()
                assert status.pop("kind") == kind
            else:
                status = request("audio/disconnect")
            assert status == {
                "status": "disconnected",
                "device": None,
                "error": None,
                "format": None,
            }
            deadline = time.monotonic() + 5
            old, _ = streams[kind]
            while old.read(sizes[kind]):
                assert time.monotonic() < deadline, "old stream did not end"
            if kind == "video":
                on = request("video/connect", {"device": "mock"})
            else:
                reply = await c.call_tool(
                    "connect_device", {"kind": kind, "device": "mock"}
                )
                assert not reply.is_error
                on = reply.structured_content.copy()
                assert on.pop("kind") == kind
            assert on["status"] == "connected" and on["error"] is None
            assert on["format"]["generation"] != generation[kind]
            generation[kind] = on["format"]["generation"]
            streams[kind] = subscribe(kind)

            # Ignore bytes already queued before reconnection.
            after = request("clock")["now_us"]
            deadline = time.monotonic() + 5
            live, previous = streams[other]
            while True:
                packet = live.read(sizes[other])
                assert len(packet) == sizes[other] and time.monotonic() < deadline
                seq, stamp = marker(other, packet)
                assert seq > previous and 0 < stamp <= now(), (
                    other,
                    seq,
                    previous,
                    stamp,
                )
                if stamp > after:
                    break
                previous = seq
            current = (await c.call_tool("status", {})).structured_content
            assert current[other] == state[other]
            assert current[kind] == on
            assert current["input"] == state["input"]
            assert request("input/poll", key)["status"] == "pending"
            state = current

    cancelled = request("input/cancel", key)
    assert cancelled["status"] == "cancelled" and cancelled["sent"] == 0
    assert not (await c.call_tool("stop", {})).is_error
    print("bidirectional stream isolation, generation change and queued input retained")
    return press, key["request_id"]


def verify(root):
    global port
    proc, port = launch(
        sys.argv[1],
        root,
        """input="mock"
video="mock"
audio="mock"
mock_width=320
mock_height=180
max_pending=2
max_captures=3
[log]
observation=true
execution=true
request=true
images=true
access=true
events_bytes=1024
files=64
""",
    )
    try:
        request("clock", expected=403, extra={"Host": "other.local"})
        request("clock", expected=403, extra={"Origin": "null"})
        request("clock", expected=415, extra={"Content-Type": "text/plain"})
        request("clock", expected=413, data={"x": "a" * (4 << 20)})
        startup = request("status")
        first_generation = request("video/format")["generation"]
        for k in ["video", "audio", "input"]:
            request(k + "/status")
            if "--mock-only" not in sys.argv:
                request(k + "/list")
            request(k + "/connect", {"device": "mock"}, 409)
            generation = None
            if k != "input":
                generation = request(k + "/format")["generation"]
                request(k + "/stream?generation=" + str(generation))
            request(k + "/disconnect")
            request(k + "/connect", {"device": "mock"})
            if generation:
                assert (
                    request(k + "/stream?generation=" + str(generation), expected=409)[
                        "code"
                    ]
                    == "format_changed"
                )
        raw, res = request(
            "video/observe", {"format": "raw", "after_us": request("clock")["now_us"]}
        )
        assert (
            res.getheader("X-Iota-Generation") == request("video/format")["generation"]
        )
        assert len(raw) == 320 * 180 * 3
        request("video/observe", {"after_us": 2**63 - 1, "wait_us": 0}, 409)
        assert request("video/observe", {"max_width": 128})[0].startswith(b"\x89PNG")
        cmd = {"commands": [{"patch": {"press": ["A"]}, "hold_us": 50000}]}
        req = request("input/dispatch", dict(cmd, start_us=now() + 2_000_000))
        assert request("input/dispatch", cmd, 409)["code"] == "queue_full"
        key = {"request_id": req["request_id"]}
        assert request("input/poll", key)["status"] == "pending"
        assert request("input/cancel", key)["sent"] == 0
        request("input/cancel_all")
        request("input/stop")
        # Choose button based on a raw pixel, schedule against the frame's timestamp.
        button = "A" if raw[-1] < 128 else "B"
        due = int(res.getheader("X-Iota-At-Us")) + 1000000
        result = request(
            "input/act",
            {
                "commands": [
                    {"at_us": due, "patch": {"press": [button]}, "hold_us": 20000}
                ]
            },
        )
        assert result["sent_us"][0] >= due
        request("input/poll", {"request_id": result["request_id"]}, 404)
        skipped = (
            {"/video/list", "/audio/list", "/input/list"}
            if "--mock-only" in sys.argv
            else set()
        )
        assert set(spec["paths"]) - skipped == seen
        press, cancelled_id = asyncio.run(tools())
    finally:
        stop(proc)
    logs = next((root / "logs").glob("iota-*"))
    events = [
        json.loads(line)["data"]
        for file in logs.glob("events*.jsonl")
        for line in file.read_text(encoding="utf8").splitlines()
    ]
    executions = [e["value"] for e in events if e["kind"] == "execution"]
    assert not any(e.get("request_id") == cancelled_id for e in executions)
    assert [
        e["sent_us"] for e in executions if e.get("request_id") == press["request_id"]
    ] == press["sent_us"]
    assert any(
        e["kind"] == "request" and e["value"]["request_id"] == cancelled_id
        for e in events
    )
    images = [
        e["value"]["image"]
        for e in events
        if e["kind"] == "observation" and "image" in e["value"]
    ]
    assert len(images) == len(list((logs / "images").glob("*.png"))) >= 10
    assert all((logs / f).read_bytes().startswith(b"\x89PNG") for f in images)
    # The next instance issues the same internal sequence numbers.
    proc, port = launch(
        sys.argv[1], root, 'input="mock"\nvideo="mock"\nmock_width=32\nmock_height=24\n'
    )
    try:
        assert request("status")["instance_id"] != startup["instance_id"]
        new = request("input/dispatch", dict(cmd, start_us=now() + 60_000_000))
        request("input/cancel", key, 404)
        assert (
            request("input/poll", {"request_id": new["request_id"]})["status"]
            == "pending"
        )
        assert (
            request("video/stream?generation=" + first_generation, expected=409)["code"]
            == "format_changed"
        )
        request("input/stop")
    finally:
        stop(proc)
    print(len(seen), "HTTP paths,", len(images), "images, normal shutdown")


def verify_shutdown(root):
    """Leave both request bodies in progress through Ctrl+Break."""
    root.mkdir()
    proc, port = launch(
        sys.argv[1],
        root,
        'input="mock"\n[log]\naccess=true\nrequest=true\nexecution=true\n',
    )
    with ExitStack() as connections:
        try:
            args = {"commands": [{"patch": {"press": ["A"]}}]}
            rpc = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "dispatch", "arguments": args},
            }
            for path, data in [("/api/v1/input/dispatch", args), ("/mcp", rpc)]:
                sock = connections.enter_context(
                    socket.create_connection(("127.0.0.1", port), timeout=5)
                )
                body = json.dumps(data).encode()
                # A complete JSON value is still an incomplete HTTP request.
                headers = (
                    f"POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
                    "Content-Type: application/json\r\n"
                    "Accept: application/json, text/event-stream\r\n"
                    f"Content-Length: {len(body) + 1}\r\nExpect: 100-continue\r\n\r\n"
                )
                sock.sendall(headers.encode())
                stream = connections.enter_context(sock.makefile("rb"))
                assert stream.readline().split()[1] == b"100"
                sock.sendall(body)
        finally:
            stop(proc)

    logs = next((root / "logs").glob("iota-*"))
    access = [
        json.loads(line)["data"]["value"]
        for line in (logs / "access.jsonl").read_text(encoding="utf8").splitlines()
    ]
    assert sorted(
        (a["path"], a["status"]) for a in access if a["path"] != "/api/v1/clock"
    ) == [("/api/v1/input/dispatch", 503), ("/mcp", 500)], access
    events = [
        json.loads(line)["data"]
        for line in (logs / "events.jsonl").read_text(encoding="utf8").splitlines()
    ]
    assert any(e["kind"] == "execution" for e in events)
    assert all(
        e["kind"] != "request" and "request_id" not in e["value"] for e in events
    ), events
    print("HTTP and MCP shutdown during body reception, no input accepted")


def verify_active_shutdown(root):
    """Disconnect one MCP caller while the other callers and streams stay open."""
    root.mkdir()
    proc, port = launch(
        sys.argv[1],
        root,
        'input="mock"\nvideo="mock"\naudio="mock"\nmock_width=32\nmock_height=24\n'
        "[log]\naccess=true\nrequest=true\nexecution=true\nobservation=true\nimages=true\n",
    )
    with ExitStack() as stack:

        def client():
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            stack.callback(conn.close)
            return conn

        try:
            streams = []
            for kind in ("video", "audio"):
                conn = client()
                conn.request("GET", f"/api/v1/{kind}/stream")
                stream = stack.enter_context(conn.getresponse())
                assert stream.status == 200 and stream.read(1)
                streams.append(stream)
            args = {"commands": [{"offset_us": 60_000_000, "patch": {"press": ["A"]}}]}
            rpc = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "act_and_observe", "arguments": args},
            }

            def submit(path, data):
                conn = client()
                conn.request(
                    "POST",
                    path,
                    json.dumps(data),
                    {
                        "Content-Type": "application/json",
                        "Accept": "application/json, text/event-stream",
                    },
                )
                return conn

            # Different connections can reuse the same JSON-RPC id. Only the
            # abandoned caller has a capture due before shutdown.
            abandoned = {
                "commands": [{"offset_us": 60_000_000, "patch": {"press": ["B"]}}],
                "capture_offsets_us": [0, 30_000_000],
            }
            lost = submit(
                "/mcp", dict(rpc, params=dict(rpc["params"], arguments=abandoned))
            )
            calls = [submit("/api/v1/input/act", args), submit("/mcp", rpc)]
            deadline = time.monotonic() + 5
            while post(port, "input/status")["pending_commands"] != 3:
                assert time.monotonic() < deadline, "input was not accepted"
            while not (first := next(root.glob("logs/iota-*/images/*.png"), None)):
                assert time.monotonic() < deadline, "first capture was not saved"
                time.sleep(0.01)
            lost.close()
            assert post(port, "input/status")["pending_commands"] == 3
        finally:
            stop(proc)
        for conn in calls:
            with conn.getresponse() as response:
                assert response.status == 200
                report = json.load(response)
                if "result" in report:
                    report = report["result"]["structuredContent"]["input"]
                assert report["status"] == "cancelled" and report["sent"] == 0
                assert report["reason"]["code"] == "shutdown"
        for stream in streams:
            stream.read()  # Require the final chunk on a writable connection.

    logs = next((root / "logs").glob("iota-*"))
    assert (logs / ".finished").exists()
    access = [
        json.loads(line)["data"]["value"]
        for line in (logs / "access.jsonl").read_text(encoding="utf8").splitlines()
    ]
    for path in ("/api/v1/input/act", "/mcp"):
        assert [a["status"] for a in access if a["path"] == path] == [200], access
    events = [
        json.loads(line)["data"]
        for line in (logs / "events.jsonl").read_text(encoding="utf8").splitlines()
    ]
    requests = [e["value"] for e in events if e["kind"] == "request"]
    assert len(requests) == 3
    lost_id = next(r["request_id"] for r in requests if r["args"] == abandoned)
    assert first.read_bytes().startswith(b"\x89PNG")
    assert any(
        e["kind"] == "observation"
        and e["value"]["request_id"] == lost_id
        and e["value"].get("image") == f"images/{first.name}"
        for e in events
    )
    assert [e["value"]["reason"] for e in events if e["kind"] == "execution"] == [
        "connect",
        "shutdown",
    ], events
    print("MCP disconnect retained capture and input, other callers received shutdown")


def verify_stalled_connections(root):
    root.mkdir()
    proc, port = launch(
        sys.argv[1],
        root,
        'input="mock"\nvideo="mock"\nmock_width=1920\nmock_height=1080\n'
        "timeout_us=10000000\nshutdown_us=3000000\n[log]\nexecution=true\n",
    )
    with socket.socket() as sock, socket.socket() as headers:
        try:
            headers.connect(("127.0.0.1", port))
            headers.sendall(b"POST /api/v1/clock HTTP/1.1\r\nHost: ")
            sock.settimeout(5)
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            sock.connect(("127.0.0.1", port))
            sock.sendall(
                f"GET /api/v1/video/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n".encode()
            )
            assert sock.recv(4096, socket.MSG_PEEK).startswith(b"HTTP/1.1 200")
            # Let several 6 MiB frames back up without reading any bytes.
            time.sleep(0.5)
            post(port, "input/act", {"commands": [{"patch": {"press": ["A"]}}]})
            assert post(port, "input/status")["state"]["buttons"] == ["A"]
        finally:
            stop(proc)
    logs = next((root / "logs").glob("iota-*"))
    assert (logs / ".finished").is_file()
    last = json.loads(
        (logs / "events.jsonl").read_text(encoding="utf8").splitlines()[-1]
    )
    neutral = last["data"]["value"]
    assert neutral["reason"] == "shutdown" and not neutral["state"]["buttons"]
    assert neutral["error"] is None
    print("shutdown with incomplete headers and stalled stream reader")


def verify_deadline(root):
    root.mkdir()
    proc, _ = launch(sys.argv[1], root, 'shutdown_us=1\nvideo="mock"\nmock_fps=1\n')
    try:
        proc.send_signal(signal.CTRL_BREAK_EVENT)
        assert proc.wait(5) == 2
    finally:
        if proc.poll() is None:
            proc.kill()
    print("shutdown deadline returned code 2")


if __name__ == "__main__":
    check_examples()
    with tempfile.TemporaryDirectory(dir="target") as d:
        verify(Path(d))
        verify_shutdown(Path(d) / "shutdown")
        verify_active_shutdown(Path(d) / "active")
        verify_stalled_connections(Path(d) / "stalled")
        verify_deadline(Path(d) / "deadline")
