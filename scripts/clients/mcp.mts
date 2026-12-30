import assert from "node:assert/strict";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { CallToolResultSchema } from "@modelcontextprotocol/sdk/types.js";

const client = new Client({ name: "iota-check", version: "1" });
async function call(name: string, args: Record<string, unknown> = {}) {
  const result = CallToolResultSchema.parse(await client.callTool({ name, arguments: args }));
  assert.equal(result.isError, false, name);
  if (result.structuredContent) {
    const first = result.content[0];
    assert(first.type === "text");
    assert.deepEqual(JSON.parse(first.text), result.structuredContent);
  }
  return result;
}

try {
  // 将来の poll 応答を合成して SDK 自身の出力検証に通す。
  let simulated: Record<string, unknown> | undefined;
  await client.connect(new StreamableHTTPClientTransport(new URL("/mcp", process.argv[2]), {
    fetch: async (url, init) => {
      if (simulated && typeof init?.body === "string") {
        const req = JSON.parse(init.body);
        if (req.method === "tools/call" && req.params.name === "poll") {
          return Response.json({ jsonrpc: "2.0", id: req.id, result: {
            isError: false, structuredContent: simulated,
            content: [{ type: "text", text: JSON.stringify(simulated) }],
          } });
        }
      }
      return fetch(url, init);
    },
  }));
  // listTools で SDK が出力の検証器を準備する。実機列挙は行わない。
  const { tools } = await client.listTools();
  assert(tools.some(t => t.name === "list_video_modes"));
  for (const t of tools) {
    assert.equal(!!t.outputSchema, !["observe", "act_and_observe"].includes(t.name), t.name);
  }
  const instance_id = (await call("status")).structuredContent?.instance_id;
  assert(typeof instance_id === "string");
  for (const kind of ["input", "video", "audio"]) {
    if (kind !== "input") {
      const off = await call("disconnect_device", { kind });
      assert.equal(off.structuredContent?.kind, kind);
      assert.equal(off.structuredContent?.format, null);
    }
    const on = await call("connect_device", { kind, device: "mock" });
    assert.equal(on.structuredContent?.kind, kind);
    assert.equal(on.structuredContent?.status, "connected");
  }

  const commands = [{ replace: {} }];
  const now = (await call("clock")).structuredContent?.now_us;
  assert(typeof now === "number");
  const { structuredContent: job, _meta } = await call("dispatch", { instance_id, commands, start_us: now + 60_000_000 });
  assert.equal(_meta?.instance_id, instance_id);
  assert(typeof job?.request_id === "string");
  const key = { instance_id, request_id: job.request_id };
  await call("observe", { after_us: now, wait_us: 1_000_000 });
  const progress = await call("poll", key);
  assert.deepEqual(progress.structuredContent?.captures, [{ slot: "latest", ok: true }]);
  assert.equal(progress.content[2].type, "image");
  const cancelled = await call("cancel", key);
  assert.equal(cancelled.structuredContent?.status, "cancelled");
  assert.equal(cancelled._meta?.start_us, job.start_us);
  assert.deepEqual(cancelled._meta?.sent_us, []);
  for (const [name, args] of [["observe", {}], ["act_and_observe", { commands }]] as const) {
    const result = await call(name, args);
    assert.equal(result.structuredContent, undefined);
    assert.deepEqual(result.content.map(c => c.type), ["image"]);
  }
  await call("disconnect_device", { kind: "video" });
  const missing = await call("poll", key);
  assert.deepEqual(missing.structuredContent?.input, cancelled.structuredContent);
  assert.deepEqual(missing._meta?.captures, []);
  const input = { ...cancelled.structuredContent, reason: { code: "future", detail: "説明" } };
  const captures = [{
    slot: "latest", ok: false,
    error: { type: "urn:iota:future", code: "future", status: 409, title: "未知の問題", detail: "説明" },
  }];
  simulated = { input, captures };
  assert.deepEqual((await call("poll", key)).structuredContent, simulated);
  simulated = { input: { ...input, status: "future" }, captures };
  await assert.rejects(client.callTool({ name: "poll", arguments: key }), /schema|validation/i);
  simulated = undefined;

  const error = CallToolResultSchema.parse(await client.callTool({ name: "poll", arguments: { request_id: "missing" } }));
  assert(error.content[0].type === "text");
  assert.equal(JSON.parse(error.content[0].text).code, "request_not_found");
  assert.equal(error.isError, true);
  assert.equal(error.structuredContent, undefined);
  for (const name of ["cancel_all", "stop"]) {
    assert.equal((await call(name, { instance_id }))._meta?.instance_id, instance_id);
  }
  await call("disconnect_device", { kind: "input" });
  console.log("TypeScript MCP OK");
} finally {
  await client.close();
}
