import createClient from "openapi-fetch";
import type { paths, components } from "./schema.js";

declare const process: { argv: string[] };
const client = createClient<paths>({ baseUrl: process.argv[2] });
type Sequence = components["schemas"]["Sequence"];
type Row = Sequence["commands"][number];
// @ts-expect-error 未知のボタン
const unknownButton: Row = { patch: { press: ["UNKNOWN"] } };
// @ts-expect-error 命令がない行
const empty: Row = {};
// @ts-expect-error 時刻の文字列表現
const textTime: Row = { patch: { press: ["X"] }, at_us: "1" };

function check(value: unknown): asserts value {
  if (!value) throw new Error("TypeScript client check failed");
}

// openapi-fetch が追加情報を含む応答から既知のフィールドを読めることを確認する。
const future = createClient<paths>({
  baseUrl: process.argv[2],
  fetch: async () => Response.json({ instance_id: "boot", request_id: "job-1", start_us: 500, accepted_us: 400 }),
});
const receipt = (await future.POST("/input/dispatch", {
  body: { commands: [{ replace: {} }] },
})).data;
check(receipt?.request_id === "job-1" && receipt.start_us === 500);
// @ts-expect-error 応答の拡張を許してもフィールド名の誤記は検出する
void receipt.strat_us;

// 応答の code は拡張できる。実行状態は既知の値だけを認める。
type Act = paths["/input/act"]["post"]["responses"];
const problem: Act[400]["content"]["application/problem+json"] = {
  type: "urn:iota:future", code: "future", title: "未知の問題", detail: "説明", status: 400,
};
const reason: components["schemas"]["Reason"] = { code: "future", detail: "説明" };
// @ts-expect-error 未知の実行状態
const unknownStatus: components["schemas"]["InputProgress"] = "future";
for (const status of [400, 409, 503, 422, 200]) {
  const body = status === 200
    ? { instance_id: "boot", request_id: "job", start_us: 5, status: "failed", total: 2, sent: 1, sent_us: [7], reason }
    : { ...problem, status };
  const next = createClient<paths>({
    baseUrl: process.argv[2],
    fetch: async () => Response.json(body, {
      status,
      headers: { "Content-Type": status === 200 ? "application/json" : "application/problem+json" },
    }),
  });
  const reply = await next.POST("/input/act", { body: { commands: [{ replace: {} }] } });
  if (status === 200) {
    check(reply.data?.reason?.code === "future" && reply.data.sent === 1);
  } else {
    check(reply.error?.code === "future" && reply.error.status === status);
  }
}

const video = (await client.POST("/video/format", { body: {} })).data;
const audio = (await client.POST("/audio/format", { body: {} })).data;
check(video && audio);
const frameSize = video.width * video.height * 3;
for (const format of ["png", "raw"] as const) {
  const shot = await client.POST("/video/observe", {
    body: { format, after_us: 0 }, parseAs: "arrayBuffer",
  });
  check(shot.response.status === 200 && shot.data);
  const headers = shot.response.headers;
  check(headers.get("X-Iota-Generation") === video.generation);
  check(Number(headers.get("X-Iota-Width")) === video.width);
  check(Number(headers.get("X-Iota-Height")) === video.height);
  check(Number(headers.get("X-Iota-At-Us")) > 0);
  if (format === "png") {
    check(headers.get("Content-Type") === "image/png");
    check(new DataView(shot.data).getUint32(0) === 0x89504e47);
  } else {
    check(headers.get("Content-Type") === "application/octet-stream");
    check(shot.data.byteLength === frameSize);
  }
}
const badShot = await client.POST("/video/observe", {
  body: { max_width: 0 }, parseAs: "arrayBuffer",
});
check(badShot.response.status === 400 && badShot.error?.code === "invalid_argument");

for (const [path, info, size] of [
  ["/video/stream", video, 4],
  ["/audio/stream", audio, 480 * audio.channels * 2],
] as const) {
  const reply = await client.GET(path, {
    params: { query: { generation: info.generation } }, parseAs: "stream",
    signal: AbortSignal.timeout(5000),
  });
  if (path === "/video/stream" && reply.response.status === 503) {
    check(reply.error?.code === "device_error");
  } else {
    check(reply.response.status === 200 && reply.data);
    const reader = reply.data.getReader();
    try {
      const mp4 = path === "/video/stream";
      check(reply.response.headers.get("Content-Type") === (mp4 ? "video/mp4" : "application/octet-stream"));
      check(reply.response.headers.get("X-Iota-Generation") === info.generation);
      const prefix = new Uint8Array(2 * size);
      let received = 0;
      while (received < prefix.length) {
        const chunk = await reader.read();
        check(!chunk.done);
        prefix.set(chunk.value.subarray(0, prefix.length - received), received);
        received += chunk.value.byteLength;
      }
      if (mp4) check(new TextDecoder().decode(prefix.slice(4)) === "ftyp");
    } finally {
      await reader.cancel();
    }
  }
  const stale = await client.GET(path, {
    params: { query: { generation: "stale" } }, parseAs: "stream",
  });
  check(stale.response.status === 409 && stale.error?.code === "format_changed");
}

const active = (await client.POST("/input/connect", { body: { device: "mock" } })).data;
check(active?.status === "connected" && active.target);
const reconnect: components["schemas"]["InputConnect"] = active.target;
const instance_id = (await client.POST("/status", { body: {} })).data?.instance_id;
check(instance_id);
const clock = (await client.POST("/clock", { body: {} })).data;
check(clock);
const start = clock.now_us + 20_000;
const relative: Sequence = {
  instance_id,
  start_us: start,
  commands: [
    { replace: { buttons: ["X"] }, hold_us: 30_000 },
    { patch: { press: ["L"] }, offset_us: 10_000 },
  ],
};
const absolute: Sequence = {
  commands: [
    { patch: { press: ["L"] }, at_us: start + 10_000 },
    { replace: { buttons: ["X"] }, at_us: start, hold_us: 30_000 },
  ],
};
for (const body of [relative, absolute]) {
  const job = (await client.POST("/input/dispatch", { body })).data;
  check(job?.start_us === start && job.instance_id === instance_id);
  const result: components["schemas"]["Result"] | undefined = (await client.POST("/input/poll", {
    body: { instance_id, request_id: job.request_id, wait_us: 2_000_000 },
  })).data;
  check(result?.start_us === start && result.status === "completed" && result.sent === 3);
  check(result.instance_id === instance_id && result.sent_us[2] >= start + 30_000);
  const state = (await client.POST("/input/status", { body: {} })).data?.state;
  check(state && state.buttons.length === 1 && state.buttons[0] === "L");
  const replay = await client.POST("/input/act", {
    body: { commands: [{ replace: state }] },
  });
  check(replay.data?.sent === 1);
  check((await client.POST("/input/stop", { body: { instance_id } })).data?.instance_id === instance_id);
}
const bad = await client.POST("/input/act", {
  body: { commands: [{ patch: { left: [101, 0] } }] },
});
check(bad.response.status === 400 && bad.error?.code === "invalid_argument");
check(bad.error.pointer === "/commands/0/patch/left/0");
check((await client.POST("/input/disconnect", { body: {} })).data?.status === "disconnected");
check((await client.POST("/input/connect", { body: reconnect })).data?.status === "connected");
check((await client.POST("/input/disconnect", { body: {} })).data?.status === "disconnected");
console.log("TypeScript OK");
