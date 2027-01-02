# 映像・音声と Ponkan

映像・音声の機器列挙、接続、連続ストリーム受信、PCM 形式、静止画取得、Ponkan の共有と解放待ちを説明します。Windows 汎用カメラと WASAPI の詳細は [Windows の映像・録音デバイス](windows.md) を参照してください。

## 接続から受信まで

同一 PC の `http://127.0.0.1:10740/api/v1/` を使用します。`POST` にはすべて `Content-Type: application/json` と本文（引数なしは `{}`）を付けます。

1. **列挙**: `POST video/list` または `POST audio/list` に `{}` を送ります。
   - `devices` に `device`（接続用識別子）と `name`（表示名）の配列が返ります。
   - 一部の取得方式を列挙できなくても、取得できた他方式の候補を `devices` に返し、失敗理由を `warnings` 配列と診断ログに残します。
2. **接続**: `POST video/connect` / `POST audio/connect` に `{"device": "<list の device>"}` を渡します。
   - 模擬機器は TOML で該当系統に `"mock"` を指定して起動した場合だけ `{"device": "mock"}` で再接続できます。
   - 既に接続中なら `409 already_connected` です（起動時接続も同じ）。切替時は先に `disconnect` を呼びます。
3. **状態確認**: `POST video/status` / `POST audio/status` で `status`、`device`、`error`、`format` を確認します。
   - `status` は `disconnected` / `connecting` / `connected` / `releasing` / `failed` のいずれかです。
   - `connecting`（接続処理中）と `releasing`（解放中）は完了を待って再照会します。`releasing` 中も `error` が残る場合があります。`format` が入るのは `connected` のときだけです。
   - 異常停止（`failed`）時は `device` と `error` が残り、`format` は `null` になります。原因を確認してから明示的に再接続してください。未接続状態での `disconnect` も成功し、異常状態と `error` を解消できます。
4. **形式と世代の取得**: `POST video/format` / `POST audio/format` で配信形式と接続世代（`generation`）を取得します。
   - 映像の例: `{"generation": "8cf2-g1", "width": 1920, "height": 1080, "fps": 60.0, "pixel_format": "bgr24", "codec": "h264", "bitrate_bps": 16000000}`
   - 音声の例: `{"generation": "8cf2-g2", "rate": 48000, "channels": 2, "sample": "s16le"}`
   - 音声形式は取得元により異なるため、映像から推定せず必ず `audio/format` で確認してください。
5. **連続配信の受信**: 取得した `generation` をクエリに付けて `GET video/stream?generation=...` / `GET audio/stream?generation=...` を開きます。
   - 応答本文は機器が接続されている間ずっと続きます。**本文全体を一括読み込みせず、チャンク単位で読み進めてください。**
   - HTTP チャンクの境界はフレームやサンプル組の境界と一致しません。映像は MP4 ボックスの長さ、音声は `1 サンプルのバイト数 × channels` バイトの単位で区切り、末尾の不完全な端数は破棄します。

### 汎用映像の入力形式

未接続のカメラやキャプチャーボードを選び、`POST video/modes` または MCP の `list_video_modes` に `{"device":"一覧で得た識別子"}` を渡します。機器を一時的に開くため、接続中の対象には `already_connected` を返します。同じ機器の列挙要求は処理を共有します。列挙の途中で別機器の形式を照会した場合や、対象に接続しようとした場合は `device_releasing` です。タイムアウト後も OS が機器を解放するまで待ってください。

返る `modes` の各要素は、機器が提示するネイティブ形式のうち IOTA が対応する候補です。Windows は `YUYV`、`NV12`、`MJPEG`、`BGR24`、Linux はこの4形式と `RGB24` に対応します。帯域や変換処理によっては接続できない場合があります。

```json
{"width":1920,"height":1080,"fps":{"numerator":60000,"denominator":1001},"format":"YUYV"}
```

`video/connect` と MCP の `connect_device`（`kind="video"`）は、この要素または一部の項目を `mode` に指定できます。たとえば `"mode":{"width":1280,"height":720}` は解像度だけを指定します。入力形式名は大文字・小文字を区別し、毎秒フレーム数は正の整数の分数で比較します。指定した条件をすべて満たす候補が使えない場合は接続に失敗します。候補が複数ある場合や指定を省いた場合は 1920×1080 との幅・高さの差の和、60 fps との差の順に小さいものを優先します。同順位なら YUYV、NV12、その他の順に優先し、同じ優先度では機器の列挙順で試します。候補の形式設定に失敗したら、指定条件を満たす次の候補を試します。接続成立後の取得・復号失敗では別の形式に切り替えません。

静止画の内部形式は BGR24 です。YUYV と NV12 では機器が通知する色行列と量子化範囲を個別に使います。取得できない値や解釈できない値には、色行列なら BT.709、量子化範囲ならリミテッドレンジを使います。通知値が実際の映像と異なると、色ずれや黒潰れ、白飛びが生じることがあります。MJPEG は JPEG デコーダーで復号し、RGB24 と BGR24 は各色の値を維持します。

起動時の指定には TOML の `video_mode` を使います。再接続の要求に起動時の条件は引き継がれません。模擬映像と Ponkan は形式の列挙・指定の対象外です。音声は自動選択です。

### Linux の V4L2 映像（Experimental）

`video/list` では読み書き可能な `/dev/videoN` のうち、単一プレーンの映像取得とストリーミングに対応するノードを `v4l2:/dev/video0` のように返します。メタデータ専用ノードとメモリ間変換用の機器は除きます。番号は再起動や抜き差しで変わる場合があります。利用者に対象ノードの読み書き権限が必要です。

各辺の上限は 8192 px です。連続・段階指定の範囲は両端と自動選択用の代表候補を列挙し、接続時は明示された条件も調べます。ドライバーの確定値が候補と異なる場合は採用しません。取得時刻はバッファを受け取った直後、復号・色変換の前に記録します。

### Linux の ALSA 音声（Experimental）

`audio/list` から録音用のハードウェア PCM（例 `alsa:hw:2,0`）を選びます。番号はカード番号と PCM デバイス番号です。再接続時は一覧を確認してください。入力は ALSA の `hw` から直接取得します。`default`、`plughw` や任意のプラグインは指定できません。PipeWire など別のアプリが占有していると接続できない場合があります。

48 kHz・2 ch・`s16le` を優先し、機器が受け付けたサンプル形式、チャンネル数、サンプリング周波数を `audio/format` に返します。再サンプリングやチャンネル変換は行いません。抜線や録音バッファの取りこぼしで停止した場合は状態を確認し、再接続してください。

### 接続世代と再接続

- `generation` は接続ごと・サーバー起動ごとに発行される文字列です（上の例は短縮表記）。`format` が返した値をそのまま URL エンコードして渡します。
- 照会後に取得元が変わっていれば `409 format_changed`、切断中なら `409 disconnected` を返します。クエリを省略すると接続時点の世代が使われ、応答ヘッダー `X-Iota-Generation` で確認できます。
- 配信が終了（EOF）または `409 format_changed` になったら、`status` で機器状態を確認して必要に応じて明示的に再接続し、`format` で新しい形式と世代を再取得してからストリームへ再接続します。サーバー再起動をまたぐ場合も同じです。

## 映像配信

`GET video/stream` の応答は `video/mp4` です。初期化セグメント（`ftyp`、`moov`）を受け取り、先頭のキーフレームから映像を復号します。以降は映像 1 枚ごとに `moof` と `mdat` が届きます。各ボックスは先頭 4 バイトがヘッダーを含む長さ（ビッグエンディアン）、続く 4 バイトが種類です。時刻は取得時刻を基にしたマイクロ秒単位です。MSE では先頭の再生時刻をゼロに合わせるため、最初の `tfdt` の秒換算値を負にして `SourceBuffer.timestampOffset` に設定できます。

`video/format` の `pixel_format` は RAW 静止画の形式です。`codec` と `bitrate_bps` はプロセス共通の配信設定です。TOML の `[video_stream]` で `codec = "h264"` と `bitrate_bps = 16_000_000` が既定です。`codec = "h265"` で HEVC を選べます。受信側は初期化セグメントの `avc1`（H.264）または `hvc1`（H.265）に対応した復号器を使います。ビットレートの目標値は 1,000,000～50,000,000 bps で、実際の転送量は映像と機器によって変わります。

圧縮には Windows の Media Foundation または Linux の NVENC・VA-API に対応したハードウェアが必要です。要求した解像度や FPS に対応できない場合など、配信を開始できないときは `503 device_error` を返します。他のコーデックやソフトウェア圧縮への自動切り替えはありません。静止画は引き続き取得できます。画素の比較には [RAW 静止画](#静止画の取得) を使います。

## ストリームの受信例

### FFmpeg

模擬映像（1920×1080・60 fps）と模擬音声（48 kHz・2ch・`s16le`）を受け取る例です。

```powershell
$base = 'http://127.0.0.1:10740/api/v1'
$opts = @{ Method = 'Post'; ContentType = 'application/json'; Body = '{}' }
$vg = (Invoke-RestMethod @opts "$base/video/format").generation
$ag = (Invoke-RestMethod @opts "$base/audio/format").generation

ffmpeg -i "$base/video/stream?generation=$vg" -frames:v 1 frame.png
ffmpeg -f s16le -ar 48000 -ac 2 -i "$base/audio/stream?generation=$ag" -t 5 audio.wav
```

### Python 標準ライブラリ（連続受信・再接続）

本文全体を読み込まずに映像を MP4 ボックス単位、音声を PCM ブロック単位で読み取り、ストリーム終了や `409 format_changed` で形式・世代を再取得する最小パターンです。

```python
import json
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

BASE = "http://127.0.0.1:10740/api/v1"
SAMPLE_BYTES = {"u8": 1, "s16le": 2, "s24le": 3, "s32le": 4, "f32le": 4, "f64le": 8}

def post(path):
    req = Request(f"{BASE}/{path}", b"{}", {"Content-Type": "application/json"})
    with urlopen(req, timeout=10) as res:
        return json.load(res)

def read_exact(stream, size):
    buf = bytearray()
    while len(buf) < size:
        chunk = stream.read(size - len(buf))
        if not chunk:
            return None  # EOF: 末尾の不完全データは破棄
        buf.extend(chunk)
    return bytes(buf)

def read_box(stream, kind):
    header = read_exact(stream, 8)
    if header is None:
        return None
    size = int.from_bytes(header[:4], "big")
    if header[4:] != kind or not 8 < size <= 16_777_216:
        raise ValueError(header)
    return read_exact(stream, size - 8)

def stream_video(max_frames=3):
    received = 0
    while received < max_frames:
        info = post("video/format")
        url = f"{BASE}/video/stream?{urlencode({'generation': info['generation']})}"
        try:
            with urlopen(url, timeout=10) as res:
                if not read_box(res, b"ftyp") or not read_box(res, b"moov"):
                    continue
                while received < max_frames:
                    if not read_box(res, b"moof"):
                        break
                    frame = read_box(res, b"mdat")
                    if frame is None:
                        break  # 切断・世代交代時は format を再取得
                    received += 1
                    print("video", res.headers["X-Iota-Generation"], len(frame))
        except HTTPError as e:
            if e.code == 409 and json.loads(e.read()).get("code") == "format_changed":
                continue  # 世代が変わったので形式を再取得
            raise

def stream_audio(max_blocks=5, frames_per_block=480):
    received = 0
    while received < max_blocks:
        info = post("audio/format")
        unit = SAMPLE_BYTES[info["sample"]] * info["channels"]
        block_bytes = unit * frames_per_block
        url = f"{BASE}/audio/stream?{urlencode({'generation': info['generation']})}"
        try:
            with urlopen(url, timeout=10) as res:
                while received < max_blocks:
                    block = read_exact(res, block_bytes)
                    if block is None:
                        break
                    received += 1
                    print("audio", res.headers["X-Iota-Generation"], info["rate"], len(block))
        except HTTPError as e:
            if e.code == 409 and json.loads(e.read()).get("code") == "format_changed":
                continue
            raise
```

機器自体が切断・異常停止している場合は `video/format` や `audio/format` が `409 disconnected` になります。`status` で原因を確認し、復旧後に明示的に `connect` してから再開してください。

### 生成クライアント

生成クライアントの検証手順はリポジトリの `docs/acceptance-plan.md`（生成クライアントの検証）を参照してください。以下は対象機器が接続済みの場合の例です。

#### Python（`openapi-python-client`）

`openapi-python-client generate` には `{"content_type_overrides":{"video/mp4":"application/octet-stream"}}` を保存した JSON ファイルを `--config` で指定し、`video/mp4` をバイナリ応答として扱います。HTTP の Content-Type は `video/mp4` のままです。

`video_observe.sync_detailed` で静止画を `content` から取得できます。`video_stream` / `audio_stream` の自動生成メソッドは本文全体を読み切るため、連続配信には `get_httpx_client().stream` を使います。

```python
from iota_client import Client, models as m
from iota_client.api.video import video_format, video_observe

with Client(base_url="http://127.0.0.1:10740/api/v1") as client:
    shot = video_observe.sync_detailed(client=client, body=m.Observe(after_us=0))
    if shot.status_code != 200:
        raise RuntimeError(shot.parsed)
    print(shot.headers["X-Iota-At-Us"], len(shot.content))

    info = video_format.sync(client=client, body=m.Empty())
    if isinstance(info, m.Problem):
        raise RuntimeError(info.code, info.detail)
    with client.get_httpx_client().stream(
        "GET", "/video/stream", params={"generation": info.generation}, timeout=10
    ) as response:
        if response.status_code != 200:
            raise RuntimeError(response.status_code, response.read())
        header = next(response.iter_bytes(chunk_size=8))
        assert header[4:] == b"ftyp"
        print("ftyp", int.from_bytes(header[:4], "big"))
```

#### TypeScript（`openapi-typescript` + `openapi-fetch`）

`openapi-fetch` は既定で JSON として解釈するため、静止画は `parseAs: "arrayBuffer"`、連続配信は `parseAs: "stream"` を指定します。失敗時は `error` から `Problem` を読めます。

```typescript
import createClient from "openapi-fetch";
import type { paths } from "./schema.js";

const client = createClient<paths>({ baseUrl: "http://127.0.0.1:10740/api/v1" });
const shot = await client.POST("/video/observe", {
  body: { format: "png" as const, after_us: 0 },
  parseAs: "arrayBuffer",
});
if (!shot.data) throw shot.error;
console.log(shot.response.headers.get("X-Iota-At-Us"), shot.data.byteLength);

const info = await client.POST("/video/format", { body: {} });
if (!info.data) throw info.error;
const { generation } = info.data;
const stream = await client.GET("/video/stream", {
  params: { query: { generation } },
  parseAs: "stream",
});
if (!stream.data) throw stream.error;

const reader = stream.data.getReader();
try {
  const header = new Uint8Array(8);
  let pos = 0;
  while (pos < header.length) {
    const { value, done } = await reader.read();
    if (done) throw new Error("MP4 ヘッダーが不完全です");
    const part = value.subarray(0, header.length - pos);
    header.set(part, pos);
    pos += part.length;
  }
  console.log(new TextDecoder().decode(header.slice(4)), new DataView(header.buffer).getUint32(0));
} finally {
  await reader.cancel();
}
```

上は最初の MP4 ボックスのヘッダーを確認して閉じる例です。連続して読む場合は、チャンクで読み越した分を次の読み取りへ引き継いでください（音声もサンプル組の途中で区切られることがあります）。

## PCM の読み方

`sample` は 1 チャンネル分の表現を示します。複数バイトの値はすべてリトルエンディアンです。

| `sample` | 表現 | バイト数 | 無音時の埋め値（1 バイトごと） |
|---|---|---:|---|
| `u8` | 符号なし整数 | 1 | `0x80` |
| `s16le` | 符号付き整数 | 2 | `0x00` |
| `s24le` | 符号付き整数 | 3 | `0x00` |
| `s32le` | 符号付き整数 | 4 | `0x00` |
| `f32le` | 単精度浮動小数点数 | 4 | `0x00` |
| `f64le` | 倍精度浮動小数点数 | 8 | `0x00` |

同時刻の全チャンネルを 1 組とし、`バイト数 × channels` バイトで区切ります（例: 6ch の `s24le` は 18 バイトで 1 組）。受信途中で余ったバイトは次の読み取り分とつなぎます。`rate` は 1 秒あたりの組数で、小数になる場合があります。

## 静止画の取得

`POST /api/v1/video/observe` に `{}` を送ると最新の原寸 PNG を返します。条件を指定する例: `{"format": "raw", "max_width": 640, "after_us": 12345678, "wait_us": 500000}`（12,345,678 µs より後の画像を最大 500 ms 待ち、幅 640 以下の BGR24 を取得）。

応答ヘッダーに `X-Iota-Width`、`X-Iota-Height`、`X-Iota-At-Us`、`X-Iota-Generation` が付きます。

- 待機条件
  - `after_us` 省略かつ正の `wait_us`: 要求時刻より後の画像を待機します。
  - 両方省略、または `wait_us: 0` のみ: 即時取得します（未到着なら `no_frame`）。
  - 時間内に条件を満たさない場合は `frame_not_ready`、待機中の切断は `disconnected` を返します。
- 同一 µs に複数枚届いた場合は最後の画像を保持します。指定時刻ちょうどの画像は待機条件を満たしません。
- 縮小は指定上限を原寸で制限し、縦横比を保って整数寸法に切り捨てます。各辺は最小 1 px で、最近傍の切り捨て座標を参照します。取得時刻は縮小・PNG 化前の値を維持します。
- HTTP の PNG と MCP の画像は同じ処理で RGB 8 ビット PNG にします。画像保存が有効な場合、PNG 応答はそのまま保存し、RAW 応答は記録スレッドで PNG 化します。応答用 PNG と RAW からの保存用 PNG では圧縮設定が異なるため、同じ画素でも圧縮後のバイト列は異なり得ます。

## Ponkan の利用

### 事前準備（未同梱）

Linux（Experimental）では CPU に対応する [FTDI D3XX 1.1.8](https://ftdichip.com/drivers/d3xx-drivers/) を導入し、信頼できる共有ライブラリの検索先に `libftd3xx.so` を配置します。機器への読み書きを利用者に許可し、別アプリを閉じてから 3DS の電源を入れます。D3XX がない場合、映像・音声の列挙結果には Ponkan の警告が残ります。汎用機器の取得には不要です。

Windows 11 x64 では [FTDI D3XX 1.4.0.6 の WinUSB 版](https://ftdichip.com/drivers/d3xx-drivers/) を使います。WDF 版の `FTD3XX.dll` は読み込みません。ドライバーを切り替えると、同じ Ponkan を使う WDF 専用のアプリは接続できなくなります。

1. Ponkan を使うアプリを終了し、対象のボードに `WU_FTD3XX_Driver` の WinUSB ドライバーを適用します。
2. `WU_FTD3XXLib/Dynamic/x64/FTD3XXWU.dll` を `iota.exe` と同じフォルダに置きます。
3. 接続前に 3DS 本体の電源を入れて画面を表示します。

Windows では、接続時に残ったデータの読み捨てが期限を超えるか、最初の構成読み取りがタイムアウトすると、対象の USB ポートをリセットすることがあります。本体の電源が切れていても、機器が一時的に一覧から消えることがあります。接続に失敗したら、電源と再列挙の結果を確認してから明示的に接続してください。

### 識別子と共有

- シリアル番号がある機器は `ponkan:serial:<各バイトの小文字 16 進>`、空なら `ponkan:index:<D3XX 列挙番号>`（抜き差しで変動）で指定します。重複するシリアル番号での接続は拒否します。
- 1 プロセスで接続できる Ponkan は 1 台です。接続中の映像・音声の一覧には、その Ponkan だけが Ponkan の候補として表示されます。別の Ponkan を指定すると `409 already_connected`、最後の系統の解放中は `409 device_releasing` を返します。切り替えるには使用中の Ponkan の全系統を切断し、解放後に再列挙してください。複数台を使う場合は待受ポートを分けてプロセスを起動します。
- 同じ識別子の映像と音声は 1 つの `ponkan-device` 接続と取得スレッドを共有します。片方が利用中でも、もう片方の一覧に同一機器が表示されます。
- 片方だけ切断しても他方が利用中ならハンドルを維持し、最後の系統を切断した時点で解放します。解放完了までは映像・音声どちらから同じ Ponkan を指定しても `409 device_releasing` になります。
- 共通の取得エラー時は両系統を終了しますが、片方だけの途絶はその系統の配信・観測だけを終了します。接続直後などに起きる一時的な転送長異常はその回だけ破棄し、待機タイムアウトが起きても次の読み取りを続けます。有効な転送が `timeout_us` 以上届かない場合は取得途絶タイマーが働きます。自動再接続は行いません。

### 映像・音声形式

| 項目 | 仕様 |
|---|---|
| 取得時刻 | 同一転送の `captured_at_100ns` を 10 で割り、端数を切り捨てた µs |
| 映像 | 上画面 400×240 と下画面 320×240 を中央揃えで縦に合成した 400×480 の BGR24（公称 60 fps は目安。実際の送信は取得に追随） |
| 音声 | `67,027,964 / 2,048` Hz（約 32,728.498 Hz）、ステレオ `s16le`（再サンプリングなし。PCM のない転送では音声途絶タイマーをリセットしない） |

## バッファと計測

- 取得スレッドはネットワーク書き込みを待ちません。
  - 映像: 購読者間で圧縮結果を共有します。未送信の断片が共有バッファ（4 枚）から失われた場合は、次のキーフレームから再開します。最後の購読者が切断すると圧縮を停止します。
  - 音声: 受信者ごとにバイト位置を管理し、共有バッファ容量を超過して遅れた受信者だけを最古の残存位置へ進めます。
- 音声バッファ容量は `audio_buffer_us × rate / 1,000,000` の端数切り捨て（最小 1 組）です。HTTP 層や OS に引き渡し済みのデータは容量に含めません。
- 取得途絶は、接続開始→初期化完了、初期化完了→初回データ、以降の各データ到着間隔を `timeout_us` で監視します。
- 模擬信号には計測用の連番と取得時刻を埋め込んでいます（縮小前の RAW と PCM のみ。実機信号には入れません）。
  - 配信の計測には MP4 の `mfhd` の連番と `tfdt` の時刻を使います。圧縮後の画素から最下位ビットは復元できません。
  - 模擬映像: 色帯上に十進連番を描画し、1 枚の先頭 128 バイトの最下位 1 ビットに埋め込みます。
  - 模擬音声: 48 kHz ステレオ `s16le` の 1 kHz 正弦波を 480 組ずつ生成し、先頭 128 サンプル（左右交互 64 組、区間先頭から 0, 2, …, 254 バイト目）の最下位 1 ビットに埋め込みます。
  - ビット配置: 前半 64 ビットが 0 始まりの連番（`u64`）、後半 64 ビットがサーバー時計による取得時刻 µs（`i64`）で、いずれも下位ビット順です。

## 切断と解放待ち

明示切断（`disconnect`）では対象系統の配信と観測を終了します。共有中のもう片方が利用を続ける場合はその場で切断成功を返します。切断成功時の応答は操作した世代の結果（`status: "disconnected"`、`device`・`error`・`format` は `null`）を返すため、直後に別要求が再接続していた場合は `status` で現在値を確認してください。

最後の利用系統を切断すると、取得スレッドの機器解放を最長 `timeout_us` 待ちます。同じ系統への重複切断は最初の期限と結果を共有し、通信が途切れても解放を継続します。

- 期限内に取得側が読み取り・解放エラーを報告すると HTTP `503`（`device_error`）、期限超過は HTTP `503`（`release_timeout`）を返します。Windows の終了 API 失敗時の詳細は [停止と解放処理](windows.md#停止と解放処理) を参照してください。
- 期限超過後も取得側の終了までは同じ系統に再接続できません（`409 device_releasing`）。後から解放が終わっても状態照会に異常が残るため、終了後に明示 `disconnect` で異常状態を解消するか、明示 `connect` で新しい世代を開始してください。
- サーバー終了時はプロセス全体の `shutdown_us`（[起動設定・終了・ログ](settings.md)）で解放待ちを制限します。
