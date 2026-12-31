# IOTA クライアント開発ガイド

HTTP API と MCP クライアントを実装する際の共通ルール、接続手順、応答の読み方、エラーと再送判断をまとめます。

## 接続先と前提

- 同一 PC の `http://127.0.0.1:10740`（ポートは設定に合わせる）へ接続します。認証や事前セッションの確立は不要です。
- HTTP・MCP 共通で次のヘッダー制約を適用し、違反時は HTTP `403` を返します（CORS 公開は行いません）。
  - `Host`: 待受ポート付きの `127.0.0.1` または `localhost`（ポート `80` のみポート省略可）
  - `Origin`: 省略、または許可されたホスト・ポートの `http://` オリジン（`null` や重複ヘッダーは拒否）
- 同一 PC 上のすべてのクライアント（別ローカルユーザーを含む）が機器・押下状態・予約を共有します。外部公開は禁止です。接続を閉じても受理済みの予約や押下は残ります。
- 入力機器は接続した時点で全解除フレームを送信します。`stop` の作用範囲や入力仕様は [入力 API と送信規則](input.md) を参照してください。

## 接続直後の確認

まず引数なしで `POST /api/v1/status`（MCP は `status`）を呼び、全体状態を確認します。各系統は個別に状態を読むため、他クライアントの並行操作で途中から変わることがあります。

### 確認項目

| 項目 | 内容 |
|---|---|
| `instance_id` | サーバー起動ごとに変わる起動 ID です。前回から変わっていれば、以前の `request_id`・`generation`・形式情報を破棄します |
| `input` / `video` / `audio` | 各系統の接続状態です。入力には対応機能（`capabilities`）と現在の押下状態（`state`）が、映像・音声には配信形式（`format`）が入ります |
| `limits` | `max_commands` は 1 要求の展開後の基本命令数の上限（設定の `max_commands` と `max_pending` の小さい方）、`max_pending_commands` は全要求の未送信基本命令数の上限、`history` は非同期完了履歴の保持件数、`max_wait_us` は照会・観測の待機上限、`max_captures` は最終画像を含む撮影枠数の上限です |
| `mcp` | MCP の画像取得で省略した辺に適用する既定上限（`default_max_width`・`default_max_height`）です |
| `recording_errors` | 保存を停止したログ出力先と原因です。詳細は [起動設定・終了・ログ](settings.md#記録の保持と障害) を参照してください |

### 接続状態（`status`）ごとの対処

| 状態 | 対処 |
|---|---|
| `connected` | そのまま操作・観測・受信できます |
| `disconnected` | 必要な接続先を選んで `connect` します |
| `connecting` / `releasing` | 映像・音声の接続処理中または解放中です。接続を繰り返さず、少し待って状態を再照会します |
| `failed` | `error` を記録して原因を確認します。未接続状態での明示 `disconnect` も成功し、異常状態と `error` を解消できます |

### 同じ入力先への再接続

同じ設定で入力を再接続する場合は、切断前に `input.target` を控えておきます。実機のポート名は抜き差しで変わり得るため、再接続前に接続先を確認してください。

- HTTP: `input.target` のオブジェクトをそのまま `POST /api/v1/input/connect` の本文に渡します。
- MCP: 同じ階層に `"kind": "input"` を加えて `connect_device` に渡します（例: `{"kind": "input", "device": "mock"}`）。
- 生成クライアント
  - TypeScript: `target` が `null` でないことを確認してから渡します。
  - Python: 応答用モデルと要求用モデルが分かれるため、`mock` なら `MockInput.from_dict(target.to_dict())` のように変換します。

### ID・世代と画像寸法

- `instance_id`、`request_id`、`generation` はサーバーが発行する識別子です。内部形式に依存せず、返された文字列をそのまま渡してください。
  - 空文字は `invalid_argument`
  - [起動 ID を指定した入力](input.md#起動-id-を指定した入力) で `instance_id` が一致しない場合は `instance_mismatch`
  - `instance_id` を省略したか一致していて、`request_id` が旧起動のものなら `request_not_found`
  - 旧世代の `generation` は `format_changed`
- `request_id` は HTTP・MCP・活動記録で共通です。JSON-RPC の `id` とは別です。再照会と個別取消に使えるのは `dispatch` の `request_id` のみです。
- 静止画の縮小寸法はいずれの経路でも拡大を行いません。
  - MCP: 省略した辺にだけ `mcp.default_max_width` / `default_max_height` を適用します。既定が 640×480、原寸が 1920×1080 の場合、`{"max_width": 1280}` は高さ 480 に制限され 853×480 になります。大きく撮るには両辺を指定してください。
  - HTTP: 省略した辺は原寸まで使えます。

## 共通の JSON 規則

HTTP と MCP で共通する JSON 表記の制約です。

- 同一オブジェクト内でキーを繰り返さないでください。重複キーの拒否は保証しません。同時押しは `{"press": ["A"], "press": ["B"]}` ではなく `{"press": ["A", "B"]}` と書き、文字列連結を避けて辞書などからシリアライズしてください。
- 入れ子を含め、定義された項目だけを送ります。任意項目を省略するときはキー自体を省き、明示的な `null` を送らないでください。
- 整数は小数点・指数・負のゼロ（`-0`）を使わず、0 はそのまま `0` と書きます（例: `{"wait_us": 1000000}`）。`1e6`、`1000000.0`、`-0`、文字列化した数値は拒否します。
- 時刻・時間は符号付き 64 ビット整数のマイクロ秒です。`2^53 - 1` を超える値を丸めずに扱える JSON 処理を使ってください。

## HTTP API

全 26 経路の型と応答は [OpenAPI 3.1 定義](openapi.json) にあります。

- 連続配信（`video/stream`、`audio/stream`）のみ `GET`、その他はすべて `POST` です。
- `POST` は `Content-Type: application/json`、最大 4 MiB。引数がない場合も本文に `{}` を送ります。

### TypeScript で A を 80 ms 押す

Node.js 24 で、接続先と同じ版の `openapi.json` を作業ディレクトリに置きます。以下は入力を `mock` に設定した専用の IOTA で試す例です。実機を接続したプロセスや他のクライアントと共有している環境では実行しないでください。

```powershell
npm install openapi-fetch@0.15.2
npm install -D openapi-typescript@7.13.0 typescript@5.9.3
npx openapi-typescript openapi.json --default-non-nullable false -o schema.d.ts
```

以下を `press.mts` に保存します。ポートを変更した場合は `baseUrl` を合わせてください。

```ts
import createClient from "openapi-fetch";
import type { paths } from "./schema.js";

const client = createClient<paths>({ baseUrl: "http://127.0.0.1:10740/api/v1" });
const { data } = await client.POST("/status", { body: {} });
const target = data?.input.target;
if (!data || !target || !("device" in target) || target.device !== "mock") {
  throw new Error("模擬入力が必要です");
}

const result = await client.POST("/input/act", {
  body: { instance_id: data.instance_id, commands: [{ patch: { press: ["A"] }, hold_us: 80_000 }] },
});
if (!result.data) throw new Error(JSON.stringify(result.error));
const { status, sent, sent_us, reason } = result.data;
if (status !== "completed" || sent !== 2) {
  throw new Error(JSON.stringify({ status, sent, reason }));
}
console.log(sent_us);
```

```powershell
npx tsc --strict --noEmit --target es2022 --module nodenext press.mts
node press.mts
```

押下と自動解除で 2 回分の送信時刻が出ます。通信が途切れた場合、受理済みの入力は継続します。結果を後から確認する必要がある場合は `dispatch` と `poll` を使います。

### Python 標準ライブラリでの最小例

3 系統を `mock` で起動した状態で実行できます。静止画の画素から操作を選び、予約送信後の時刻より新しい画像を取得します。

```python
import json
from urllib.error import HTTPError
from urllib.request import Request, urlopen

def post(path, **args):
    req = Request(
        "http://127.0.0.1:10740/api/v1/" + path,
        json.dumps(args).encode(),
        {"Content-Type": "application/json"},
    )
    with urlopen(req) as res:
        data = res.read()
        if res.headers.get_content_type() == "application/json":
            return json.loads(data)
        return data, int(res.headers["X-Iota-At-Us"])

status = post("status")
if status["input"]["target"] != {"device": "mock"}:
    raise RuntimeError("模擬入力が必要です")
instance = status["instance_id"]
raw, acquired = post("video/observe", format="raw", after_us=0)
button = "A" if raw[-1] < 128 else "B"
due = max(acquired, post("clock")["now_us"]) + 200_000

should_stop = True
try:
    accepted = post(
        "input/dispatch",
        instance_id=instance,
        commands=[{"at_us": due, "patch": {"press": [button]}, "hold_us": 50_000}],
    )
    result = post(
        "input/poll", instance_id=instance, request_id=accepted["request_id"], wait_us=1_000_000
    )
    if result["status"] == "completed":
        png, captured = post("video/observe", after_us=result["sent_us"][-1])
        print(result["sent_us"], captured, len(png))
    else:
        print(result)
except HTTPError as error:
    if error.code != 409:
        raise
    problem = json.load(error)
    should_stop = problem["code"] != "instance_mismatch"
    raise RuntimeError(problem) from error
finally:
    if should_stop:
        post("input/stop", instance_id=instance)
```

### 時計と静止画待機

`status` の `os`（`windows` / `linux`）と `arch`（`x86_64` / `aarch64`）で実行環境を確認できます。時刻は Windows で QPC、Linux で CLOCK_MONOTONIC の値をマイクロ秒に切り捨てた整数です。Windows と WSL2 の間では時計の原点を共有しないため、接続先の `clock` で得た `now_us` を基準にします。操作列の時刻指定と競合規則は [入力 API と送信規則](input.md) を参照してください。

静止画待機（HTTP `video/observe`・MCP `observe` 共通）の挙動は次のとおりです。

| 指定 | 振る舞い |
|---|---|
| 引数なし、または `wait_us: 0` のみ | その時点の最新画像を即時返却（未到着なら `no_frame`） |
| `after_us` 省略、`wait_us > 0` | サーバーの要求時刻より**後**の画像を最大 `wait_us` µs 待つ |
| `after_us` 指定あり | `after_us` より**後**の画像が既にあれば即時返却。なければ `wait_us`（省略時は `limits.max_wait_us`、`0` なら即時判定）まで待つ |

入力送信時刻より後に取得した画像であっても、ゲーム機内での入力認識や画面反映は保証しません。連続配信の受信と世代管理は [映像・音声と Ponkan](media.md) を参照してください。

### 映像配信の受信と画素の取得

HTTP API 3.0.0 の `GET video/stream` は H.264（既定）または H.265 の fragmented MP4 を返します。復号前に `video/format` の `codec` と MP4 の初期化セグメントを確認してください。BGR24 を固定長で読んでいたクライアントは [MP4 の受信例](media.md#ストリームの受信例) に従って復号してください。FFmpeg は入力形式を自動判定できるので、`-f rawvideo`、画素形式、寸法、フレームレートの入力指定を外します。

正確な画素値が必要なときは `POST video/observe` に `{"format":"raw"}` を送り、次からは前回の `X-Iota-At-Us` を `after_us` に、待機上限を `wait_us` に指定します。最新画像を返すため、全フレームの取得は保証しません。

### RAW 静止画の受信バッファ

原寸 RAW 静止画で時々受信に時間がかかる場合は、**クライアントの TCP 受信バッファ（`SO_RCVBUF`）を 1 接続あたり 8 MiB** に設定して既定値と比較することを推奨します。対象は `POST video/observe`（`format: "raw"`）で、8 MiB は 8,388,608 バイトです。設定できない HTTP クライアントでも利用できます。

接続前に設定し、既存の接続プールを使っている場合は対象の接続を作り直します。例えば Rust の [hyper-util 0.1.22](https://docs.rs/hyper-util/0.1.22/hyper_util/client/legacy/connect/struct.HttpConnector.html#method.set_recv_buffer_size) では、クライアントの構築に使う `HttpConnector` に `connector.set_recv_buffer_size(Some(8 * 1024 * 1024))` を指定します。1 回の読み取りで 8 MiB を待つ必要はありません。

接続数に応じたメモリ使用量と CPU 負荷を確認してください。受信後の処理が追いつかない場合は、画像を使う時点での経過時間も確認します。最新画像だけでよい用途では、受信と画像処理を分け、読み終えた最新の 1 枚だけを処理待ちにします。

## MCP

Streamable HTTP の URL は `http://127.0.0.1:10740/mcp` です。全 13 ツールの定義は [docs/mcp-tools.json](mcp-tools.json) にあります。

- `POST` で `Content-Type: application/json` と `Accept: application/json, text/event-stream` を指定します。
- 応答は JSON、通知の受理は HTTP `202`。サーバー起点のイベント配信はなく `GET` は `405`、セッション ID は不要です。
- `tools/list` は全ツールを一度に返します。`cursor` は指定しないでください（未発行の値を渡すと JSON-RPC エラー `-32602`）。

### 対応プロトコル版

| 版 | 呼び出し方式 |
|---|---|
| `2025-06-18`、`2025-11-25` | `initialize` で版を合意し、以降は `MCP-Protocol-Version` ヘッダーに合意した版を指定 |
| `2026-07-28` | 初期化なしで `server/discover` を利用可。要求ごとに `MCP-Protocol-Version`・`Mcp-Method`（ツール呼び出し時は `Mcp-Name` も）を指定し、`params._meta` に同じ版・クライアント情報・機能を含める |

`2026-07-28` で Python 標準ライブラリから `clock` を呼ぶ例です。

```python
import json
from urllib.request import Request, urlopen

version = "2026-07-28"
body = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "tools/call",
    "params": {
        "name": "clock",
        "arguments": {},
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": {"name": "sample", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        },
    },
}
headers = {
    "Content-Type": "application/json",
    "Accept": "application/json, text/event-stream",
    "MCP-Protocol-Version": version,
    "Mcp-Method": "tools/call",
    "Mcp-Name": "clock",
}
req = Request("http://127.0.0.1:10740/mcp", json.dumps(body).encode(), headers)
with urlopen(req) as res:
    print(json.load(res)["result"]["structuredContent"]["now_us"])
```

### ツールの使い分け

| 目的 | ツールとポイント |
|---|---|
| 機器・入力・上限の確認 | `status({})`。すでに接続済みなら列挙や再接続は不要 |
| 汎用映像の入力形式 | `list_video_modes` の `modes` から [接続条件](media.md#汎用映像の入力形式)を選ぶ |
| 未接続機器の探索 | `list_devices({"kind": "input"})`（`kind` は `input` / `video` / `audio`）。ポート名から通信方式は判定不可 |
| 接続・切断 | `connect_device` に `kind` と各接続引数を渡します（例: `{"kind": "video", "device": "mock"}`）。入力は接続時に全解除フレームを送信します。切替時は先に `disconnect_device({"kind": "video"})` を呼びます |
| 時計の取得 | `clock({})`。サーバーの単調増加時計の現在値 `now_us`（µs）を取得します |
| 画面の確認 | `observe({})`。新しい画像を待つなら `observe({"wait_us": 1000000})` を使います |
| 短い操作と撮影 | `act_and_observe` に `commands` を送ります。押下を残さない場合は `hold_us` を指定します。操作終了時の暗黙の全解除はありません |
| 長い操作・個別取消 | `dispatch` で `request_id` を受け、`poll` で確認します。`wait_us` を省略すると即時応答し、画像は応答時点のものが返ります |
| 予約取消・全停止 | `cancel`（指定 ID のみ）と `cancel_all`（全予約）は押下を維持します。`stop` は全クライアントの全予約取消と全解除を同時に実行し、`cancelled: 0` でも接続済みなら全解除します |

A を 200 ms 押して離し、開始時・100 ms 後・終了時の 3 枠を撮影する例です。[操作列の仕様](input.md) は HTTP と共通です。

```json
{
  "jsonrpc": "2.0",
  "id": 41,
  "method": "tools/call",
  "params": {
    "name": "act_and_observe",
    "arguments": {
      "commands": [{"patch": {"press": ["A"]}, "hold_us": 200000}],
      "capture_offsets_us": [0, 100000],
      "max_width": 400
    }
  }
}
```

- `capture_offsets_us` には開始予定からの経過時間（µs）を重複なく昇順で指定し、自動解除を含む最終送信予定より前に置きます。最終画像を含めて `max_captures` 枠以内で指定してください。
- 各撮影枠はその時点で保持中の最新画像を使います。予定時刻ちょうどの取得や、枠ごとに異なるフレームになることは保証しません。
- 入力の取消・失敗を確認した時点で未着手の途中枠は欠落（`capture_skipped`）として返し、取得済み画像を残したまま最終撮影も試みます。正常完了時は予定を過ぎた途中枠も順に撮影します。

### ツール応答の読み方

`tools/list` の `outputSchema` は成功時の `structuredContent` を定義します。`content` と `_meta` は対象外です。構造化結果を返すツールでは先頭テキストにも同じ JSON が入るため、二重に処理しないでください。

| ツール | `structuredContent` の構造 | `outputSchema` |
|---|---|---|
| `status`、`clock` | 対応する HTTP 応答と共通 | あり |
| `dispatch`、`cancel_all`、`stop` | 対応する HTTP 応答から `instance_id` を除いた項目 | あり |
| `list_video_modes` | HTTP と同じ `modes` 配列 | あり |
| `list_devices`、`connect_device`、`disconnect_device` | 対応する HTTP 応答の最上位に `kind` を追加 | あり |
| `cancel` | `request_id`、`status`、`total`、`sent`、`reason` | あり |
| `poll` | `input`（上記進捗）、`captures`（応答時点の 1 枠）、異常・欠落時は `notice` | あり |
| `observe`、`act_and_observe` | `observe` はなし。`act_and_observe` は途中撮影・画像欠落・取消・入力失敗時のみ詳細を返す | なし |

- 映像・音声の切断成功はどちらも `format: null` になるため、`kind` で区別します（例: `{"kind": "video", "status": "disconnected", "device": null, "error": null, "format": null}`）。`status` の `video`・`audio` には `kind` は付きません。
- 出力を厳密に検証する場合は JSON Schema Draft 2020-12 対応の検証器を使ってください。`@modelcontextprotocol/sdk` 1.32.3 の既定検証器では、`uint` などの形式と、`prefixItems` によるタッチ座標（X は `0`～`319`、Y は `0`～`239`）の軸別上限を検査できません。入力時はサーバー側で必ず検査します。
- 応答を読むときは、まず JSON-RPC の `error` とツール結果の `isError` を確認します。引数拒否や単独観測失敗は `isError: true` で、先頭テキストに `Problem` の JSON だけが入り、成功用の `structuredContent` はありません。

### 入力結果と撮影結果の判定

`observe` は取得に成功すると、`content` に PNG だけを返します。`act_and_observe` も、途中撮影を指定せず、入力が正常に完了し、最終画像を取得できた場合は PNG だけを返します。`act_and_observe` は入力終了を確認して途中枠を確保してから、保持中の最新画像を最終枠に使います。途中画像の変換完了は待たず、入力送信前の画像になることもあります。画面が変わらなくてもすぐ再入力せず、まず `observe` で確認してください。

#### 成否の判定ルール

| 状況 | `isError` | 確認内容 |
|---|---|---|
| 撮影のみ失敗（入力は正常完了・継続中） | `false` | 入力と後続撮影は継続します。`captures[].error` と `notice` を確認し、入力は再送しないでください |
| 同期入力が `cancelled` | `false` | `input.status`・`input.sent`・`input.total`・`notice` を確認します。解除予約も消えるため `status` で押下状態を確認してください |
| 受理後の同期入力が `failed` | `true` | `input` と `captures` の詳細結果が返ります。送信済み件数（`sent`）と機器状態を確認し、自動再送しないでください |
| `poll` の照会成功（対象入力が `failed` でも） | `false` | 必ず `input.status` と `input.sent` を確認します。`pending` / `running` なら同じ `request_id` で再照会してください |

#### 詳細結果と `_meta`

`poll` と、途中撮影・異常・取消のある `act_and_observe` は詳細結果を返します。

- `input`: `status`、`sent`、`total`、`reason`（非同期のみ `request_id`）。`sent` と `total` は自動解除を含む基本命令数です。
- `captures`: 要求順に `slot`（途中枠は µs、`act_and_observe` 最終枠は `"final"`、`poll` は `"latest"`）、`ok`、失敗時の `error`。成功枠には `{"capture": 100000}` のようなテキストに続けて PNG 画像が入ります。

| `_meta` のキー | 付くツール | 内容 |
|---|---|---|
| `instance_id` | `act_and_observe`、`dispatch`、`poll`、`cancel`、`cancel_all`、`stop` | 操作を受け付けた起動 ID。受理後の送信失敗で `isError: true` になった場合も含む |
| `request_id` | `poll`、`act_and_observe` | 要求 ID。同期要求は ID での照会・個別取消ができない |
| `start_us`、`sent_us` | `poll`、`act_and_observe`、`cancel` | 開始予定時刻、送信に成功した各命令の PC 側送信時刻の配列 |
| `captures` | `observe`、`poll`、`act_and_observe` | 成功した画像のみの配列。各要素に `slot` と `image`（`at_us`、`requested_us`、`width`、`height`、`generation`、`observation_id`、`request_id`）。単独観測は `slot: "latest"`、`request_id: null` |

### 通信切断時の挙動

- `act_and_observe` の応答を失った場合、受理前か受理後かは応答だけでは判別できません。自動再送せず `status` で押下状態と未送信の基本命令数を確認してください。結果確認や個別取消が必要なら、最初から `dispatch` を使って `request_id` を控えます。`poll` の途中で切れても同じ `request_id` で再照会できます。
- サーバーは通信切断を検知すると、その要求の `observe`・`act_and_observe`・`poll` の待機と撮影処理、および `list_devices`・`list_video_modes` の列挙待ちを打ち切ります。保存依頼済みの画像は取り消されないため、タイミングにより未受信画像が保存されることがあります。
- 通信切断や JSON-RPC の `notifications/cancelled` で入力予約を取り消すことはできません。

## エラー

HTTP の失敗応答はすべて `application/problem+json` の共通型 `Problem` を返します。

```json
{
  "type": "urn:iota:command_limit_exceeded",
  "title": "命令数の上限を超えています",
  "status": 400,
  "code": "command_limit_exceeded",
  "detail": "展開後の命令数は 3 件です。上限は 2 件です",
  "pointer": "/commands"
}
```

- プログラムは `code` で分岐し、人や AI には `title` と `detail` を示します（文言は変わり得ます）。
- 該当箇所を特定できた場合のみ `pointer`（JSON Pointer）が付きます。空文字 `""` は引数全体を指します。
- [OpenAPI](openapi.json) に記載のないコードや将来の新しいコード（`default` 応答を含む）も失敗として扱い、HTTP ステータスと本文を残してください。HTTP ステータスだけで入力の再送を判断しないでください。
- 生成クライアントでの参照先
  - Python（`openapi-python-client`）: `sync_detailed` の `response.parsed.code`
  - TypeScript（`openapi-fetch`）: `response.error?.code`

### 再送判断

| 状況 | サーバー側の状態 | 対処 |
|---|---|---|
| 受付前の拒否（HTTP 4xx/5xx、MCP 引数拒否など） | 操作列は 1 件も実行されていない | `command_limit_exceeded` 等は引数を修正。`queue_full` は空きを待てるが、過去になった予定時刻は即時実行されるため再送前に時刻を見直す |
| 受付後の結果（HTTP 200 でも `failed` / `cancelled` あり） | 一部の命令が送信済みの場合がある | [入力結果](input.md#予約照会取消停止)の `status`・`sent`・`total` と機器の押下状態を確認する。未知の `reason.code` でもこれらで判断する |
| 応答なし・受理不明 | 受信途中の切断は未実行だが、受理後の切断と区別できない | 自動再送しないでください。非同期の要求 ID があれば `poll`、なければ `status` で確認します。`stop` は全クライアントに影響するため必要なときだけ使います |

### エラーコード一覧

| HTTP | `code` | 対処 |
|---:|---|---|
| 400 | `invalid_argument` | 型、ボタン名、時刻指定、値の組み合わせを修正します（本文の受信失敗でも応答可能ならこのコードになります） |
| 400 | `command_limit_exceeded` | 自動解除を含む展開後命令数を `status.limits.max_commands` 以下にします |
| 403 | `forbidden`、`mock_disabled` | 前者は `Host` / `Origin`、後者は対象系統の起動設定を確認します |
| 404 | `route_not_found`、`request_not_found` | 前者は API パス、後者は非同期の要求 ID・再起動の有無・`history` 件数を確認します |
| 405、413、415 | `method_not_allowed`、`payload_too_large`、`unsupported_media_type` | 順に HTTP メソッド、本文サイズ（最大 4 MiB）、`Content-Type` を確認 |
| 409 | `unsupported_input` | 接続機器が未対応の入力。`status` の `input.capabilities` を確認 |
| 409 | `instance_mismatch` | 指定した起動 ID と異なるため今回の要求を拒否。古い操作の後始末を打ち切り、自動再送せず `status` で接続先と押下状態を確認 |
| 409 | `queue_full` | 予約の消化を待つ。満杯でも取消と停止は実行可能 |
| 409 | `disconnected`、`already_connected`、`device_releasing` | 接続状態を確認。`releasing` なら完了を待ってから再接続 |
| 409 | `format_changed` | 配信の形式と世代を `format` で再取得 |
| 409 | `no_frame`、`frame_not_ready` | 初回画像の到着、または条件を満たす画像を待つ。観測だけを再実行する |
| 500 | `internal` | 診断ログと操作の実行状況を確認 |
| 503 | `enumeration_timeout`、`release_timeout` | 列挙または解放の待機期限超過。機器の状態を確認 |
| 503 | `device_error`、`shutting_down` | 機器異常は復旧後に明示接続。終了中なら再起動後に状態を再取得 |

#### MCP のエラー判定と固有コード

MCP の通信エラーは HTTP ステータスを確認します。たとえば `Accept` 不足では `406` が返り、本文は JSON とは限りません。未知のツール名などは JSON-RPC の `error` で返ります。IOTA の引数検証・操作失敗は `isError: true` で先頭テキストに `Problem` の JSON が入ります。この `Problem.status` は HTTP ステータス分類に対応しており、MCP 通信自体の HTTP ステータスとは独立しています。

| HTTP 分類 | MCP 固有の `code` | 意味 |
|---:|---|---|
| 400 | `capture_limit_exceeded` | 最終画像を含めた枠数が `max_captures` を超過。入力受付前に拒否 |
| 409 | `capture_skipped` | 入力の取消・失敗で未着手になった途中枠（`captures[].error` に入る）。最終撮影は試みる |
| 409 | `cancelled` | 通信切断による応答処理の中断。受理済みの入力は継続（相手への通知は保証しない） |

## 互換性とバージョン

HTTP API と MCP ツールは仕様の**安定化期間**にあります。**接続先が同じ `/api/v1` や `/mcp` でも、IOTA の更新で従来の呼び出し方が使えなくなることがあります。** 旧仕様の並行提供や移行期間は保証されないことに留意してください。

### IOTA を更新するとき

破壊的な変更がある場合は、対象の操作、変更前後の挙動、クライアントの修正方法をリリースノートで案内します。複数の版を飛ばす場合は、途中の版の変更も確認してください。

- HTTP クライアントは、使用する IOTA に同梱の [OpenAPI 定義](openapi.json) に合わせます。コードを生成している場合は更新先の定義から再生成し、呼び出し側を検査してください。生成コードのソース互換性は保証しません。
- MCP クライアントは、更新後に `tools/list` で接続先のツール定義を取得し直してください。同梱の [MCP ツール定義](mcp-tools.json) は `result.tools` を名前順に並べた配列です。

### 要求と応答の扱い

- 要求では未知の項目と明示的な `null` を送らないでください。
- 応答（成功結果、エラー、MCP の `structuredContent`・`_meta`）では未知の項目を読み飛ばします。`Problem.code` と `Reason.code` は空でない文字列として新しい値を受け入れられるようにします。ただし、入力の実行状態 `InputProgress` は既知の列挙値のみとします。
- 再接続に使う `InputTarget` と `replace` に渡せる `State` は例外として補足項目を追加しません。外側の接続情報ごと `replace` に渡さないでください。

### 変更の分類と版番号

従来のクライアントが新しいサーバーへ同じ条件で要求を送り、従来どおり操作して結果を解釈できる場合に、後方互換性があると判断します。安定化期間中もこの基準で変更を分類します。

| 変更箇所 | 互換性を保てる例 | 破壊的な変更の例 |
|---|---|---|
| 操作と引数 | 操作の追加、省略時の挙動が変わらない任意引数の追加 | 操作の削除・改名、引数の必須化、受理範囲の縮小 |
| 応答とエラー | 補足項目や任意ヘッダーの追加、新失敗コードの追加（既存条件・意味を変えない範囲） | 必須項目の欠落、新規の `null` や列挙値の返却、画像情報の `_meta` からの移動、既存コードの改名・再利用 |
| 振る舞いと配信 | 既存指定に影響しない選択肢の追加 | API 引数の既定値、時間単位、実行順、取消効果、必須ヘッダーやバイナリ配置の変更 |

HTTP API の版は OpenAPI の `info.version` で示します。例えば `1.0.0` からの訂正は `1.0.1`、互換性を保つ追加は `1.1.0`、破壊的な変更は `2.0.0` とします。安定化期間中はメジャー番号が変わっても経路は `/api/v1` のままです。`openapi` は仕様書の書式版、`status.version` は IOTA 本体の版です。

MCP ツールの変更は IOTA のリリースノートで案内します。MCP プロトコル版が同じでも、ツールの引数や結果は変わることがあります。

待受ポートは製品の起動設定です。既定ポートだけを変更する場合は、OpenAPI の `servers` にある `port` の既定値を更新し、`info.version` と HTTP の経路、MCP の経路とツール仕様は維持します。既存の接続先に影響するため、リリースノートで新旧の番号と移行方法を案内します。
