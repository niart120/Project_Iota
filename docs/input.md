# 入力 API と送信規則

HTTP の `POST /api/v1/input/{操作名}`（本文は JSON、引数なしは `{}`）と、MCP の機器管理ツール（`list_devices`・`connect_device`・`disconnect_device` に `"kind": "input"`）および入力ツール（`dispatch`・`poll`・`cancel`・`cancel_all`・`stop`・`act_and_observe`）の仕様です。要件の背景はリポジトリの `docs/io.md` を参照してください。

## 機器の列挙と接続

### ポートの列挙

`POST /api/v1/input/list`（MCP は `list_devices({"kind": "input"})`）はポートを開かずに OS 検出済みのシリアルポートを返します。既知の Bluetooth ポートは除外し、USB 製品名や VID・PID を取得できない場合は `null` になります。模擬入力の可否は `mock_available` で確認します。

```json
{"devices":[{"port":"COM3","name":"USB Serial","vid":"16C0","pid":"0483"}],"mock_available":false}
```

列挙が `timeout_us` 以内に終わらない場合は `enumeration_timeout` を返します（OS の列挙呼び出し自体は継続し、後続の列挙要求と結果を共有します）。

### 方式・COM 番号の確認と接続

**列挙結果から通信方式は自動判定できません。また、入力機器は接続した時点で全解除フレームを送信します。** 利用者の設定や機器資料で COM 番号と通信方式を確認してから接続してください。

- 実機: `{"port": "COM3", "protocol": "3ds", "baud_rate": 115200}` のように指定します（`baud_rate` 省略可。JSON Schema は [OpenAPI 定義](openapi.json) で HTTP・MCP 共用）。
- 模擬入力: `{"device": "mock"}` を指定します（TOML で `input = "mock"` を指定して起動した場合のみ許可）。
- 接続先の切替: 先に `input/disconnect`（MCP は `disconnect_device({"kind": "input"})`）を呼んでから再接続します。

| TOML・活動記録の機器名の例 | 既定の通信速度（bps） | 対応速度（bps） |
|---|---:|---|
| `ch552:COM3` | `9600` | `9600` |
| `pokecon:COM4:115200` | `9600` | `9600`, `19200`, `38400`, `57600`, `115200` |
| `3ds:COM5`（S2/T3 New Firmware） | `115200` | `9600`, `19200`, `57600`, `115200` |
| `mock` | 通信なし | TOML で `input = "mock"` 指定時のみ利用可 |

- TOML および活動記録の `device` は `小文字の方式名:COM番号[:速度]` で表記します（`COM1`～`COM65535`、数値に先頭ゼロは不可）。
- 通信速度を省略した場合は記録の機器名にも速度を付けません。既定速度を明示した場合はその表記を保ちます（例: `3ds:COM3` と `3ds:COM3:115200` は同じ速度で動作）。
- シリアル設定は 8N1、フロー制御なし、書き込みタイムアウト 250 ms。専用の入力スレッドが接続を所有し、各命令で全状態フレームを 1 回送信します（CH552: 11 バイト、PokeCon: CRLF 終端の大文字 16 進 ASCII、3DS: 14 バイト）。ドライバー呼び出し中は停止要求もその完了を待ちます。列挙・HTTP 応答待ち・撮影処理は入力スレッドを占有しません。

### 入力状態の応答（`input/status`・接続・切断）

`input/status`（MCP では `status` の `input`）、接続成功、切断成功は同じ形式です。

```json
{
  "target": {"protocol": "3ds", "port": "COM3", "baud_rate": 115200},
  "status": "connected",
  "capabilities": {
    "buttons": ["A", "B", "HOME", "L", "R", "SELECT", "START", "X", "Y", "ZL", "ZR"],
    "dpad": true,
    "sticks": ["left", "right"],
    "touch": {"width": 320, "height": 240}
  },
  "state": {"buttons": ["A"], "dpad": "CENTER", "left": [0, 0], "right": [0, 0], "touch": []},
  "error": null,
  "pending_commands": 1
}
```

- `status` は `disconnected` / `connected` / `failed`。未接続・異常時は `target`・`capabilities`・`state` が `null` になります。
- 接続中は `target` に実効速度を含む再接続用オブジェクト（mock は `{"device": "mock"}`）、`capabilities` に対応機能（タッチ非対応は `null`）が入ります。
- `state.buttons` は押下中のボタン名の辞書順配列です。タッチ非対応機器では `state.touch` を省きます。取得した `state` は同じ機器の `replace` にそのまま渡せます。
- 送信・接続異常は `error` に残り、再接続成功または明示切断で消去されます（未接続時の明示切断も成功）。`pending_commands` は全要求の未送信基本命令数です。

## 操作列の仕様

操作列のスキーマは [OpenAPI 定義](openapi.json) にあり、HTTP の `act` / `dispatch` と MCP の `dispatch` / `act_and_observe` で共用します。JSON の表記は [共通の JSON 規則](client.md#共通の-json-規則) に従い、値のない項目は省略します（`null`・未知項目は不可）。

時刻・時間・加算結果はいずれも `0`～`9,223,372,036,854,775,807` の整数 µs です。

検査は 2 段階で行い、1 つでも不正があれば列全体を送信前に拒否します。

1. 事前検査（接続状態に非依存）: 構造、値域、重複、時刻方式の整合、命令数上限などを検査します（例: 未接続や満杯時でも `left: [101, 0]` は `invalid_argument`、`pointer: "/commands/0/patch/left/0"`）。
2. 入力スレッド検査: 接続状態、予約枠の空き、接続機器の対応機能、受付基準の時刻加算を確認し、すべて有効な場合だけ一括登録します。

### 差分（`patch`）と全置換（`replace`）

`commands` は空でない配列で、各行に `patch` または `replace` のどちらか一方だけを指定します。どちらも未実行の予約は残ります。

| 指定 | 例 | 効果 |
|---|---|---|
| 差分（`patch`） | `{"patch": {"press": ["A", "B"], "release": ["X"]}}` | A・B を押し、X を離す。指定しない要素は維持 |
| 全置換（`replace`） | `{"replace": {"buttons": ["A", "B"]}}` | A・B だけを押し、他はすべて中立 |
| 全解除（`replace`） | `{"replace": {}}` | 全要素を中立にする。予約も消すには `stop` を使用 |

- 同じ行でボタン名を重複指定できません。`press` と `release` に同じボタンを入れることも不正です。
- `patch` には 1 つ以上の変更対象が必要です（空の配列だけでは不可。タッチ解除の `"touch": []` は有効）。
- `hold_us`（`1` 以上の整数 µs）を指定すると、その行の非中立要素（押下、中心以外の十字キー・スティック、`[0, 0]` を含むタッチ座標）だけをまとめて解除する差分命令を 1 件追加します。
  - 解除だけの行には付けられません。
  - 元の状態は復元しません。解除予定は「その行の予定時刻 + `hold_us`」です。
  - 途中で同じ要素を押し直しても解除予約は残ります。省略時は上書きまで保持します。

### 相対列と絶対列

時刻の指定方式は操作列全体で 1 つに統一します（混在不可）。

| 方式 | 各行の時刻 | 列の開始予定 `start_us` |
|---|---|---|
| 相対列 | `start_us` からの経過時間 `offset_us`（省略時は `0`） | 指定した QPC 時刻。省略時は入力スレッドの受付時刻 |
| 絶対列 | 全行に QPC 時刻 `at_us` を指定（`offset_us` は不可） | 省略時は最小の `at_us`。明示する場合は最小の `at_us` 以前（各行の予定は移動しない） |

送信順は **予定時刻順 → 同時刻なら受付順 → 同一要求内は配列先頭から展開した順**（`hold_us` の自動解除は元の行の直後に展開）です。遅れが発生しても後続の予定は動かさず、過去の予定は順に速やかに送信します。

#### 相対列の例

受付直後に A を 80 ms 押し、80 ms 後に B と左スティックを 120 ms 押す例です。自動解除を含め 4 命令に展開されます（80 ms 時点の A 解除と B 押下は同時刻の別送信。1 回で切り替えるには 1 行目の `hold_us` を省き、2 行目の `patch` に `"release": ["A"]` を入れます）。

```json
{
  "commands": [
    {"replace": {"buttons": ["A"]}, "hold_us": 80000},
    {"offset_us": 80000, "patch": {"press": ["B"], "left": [50, -100]}, "hold_us": 120000}
  ]
}
```

#### 絶対列と途中撮影の例（MCP `act_and_observe`）

QPC 時刻 `5000000` から同じ操作を行い、最初の入力の 50 ms 前と押下の 40 ms 後に途中撮影する例です（実装時は `clock` の `now_us` に余裕を足した未来時刻を使います）。

```json
{
  "start_us": 4950000,
  "commands": [
    {"at_us": 5000000, "replace": {"buttons": ["A"]}, "hold_us": 80000},
    {"at_us": 5080000, "patch": {"press": ["B"], "left": [50, -100]}, "hold_us": 120000}
  ],
  "capture_offsets_us": [0, 90000]
}
```

- `capture_offsets_us` は開始予定 `start_us` からの経過時間（`0` 以上、重複なし昇順、自動解除を含む最終予定より前）を指定します。相対列の例（最終予定 `200000`）では `[40000, 140000]` は可、`200000` は不可です。
- 撮影は処理時点の最新画像を使い、過去画像は復元しません。入力との同時刻の先後やゲーム画面への反映は保証せず、撮影の成否は入力結果と独立します。

### 入力値と対応機器

| 項目 | 値域と対応機器 |
|---|---|
| `press`、`release`、`buttons` | ボタン名の配列。共通: `A`, `B`, `X`, `Y`, `L`, `R`, `ZL`, `ZR`, `HOME`。Switch（CH552 / PokeCon）: `PLUS`, `MINUS`, `LS`, `RS`, `CAPTURE`。3DS: `START`, `SELECT`。`mock` は全ボタン対応 |
| `dpad` | `CENTER`, `UP`, `UP_RIGHT`, `RIGHT`, `DOWN_RIGHT`, `DOWN`, `DOWN_LEFT`, `LEFT`, `UP_LEFT` |
| `left`、`right` | `[x, y]` 各軸 `-100`～`100`（右・下が正、`[0, 0]` が中心）。3DS では順にスライドパッド・C スティック |
| `touch` | 3DS と `mock` のみ。下画面左上 `[0, 0]`～右下 `[319, 239]`。`[]` で離す |

未対応の項目は解除指定でも拒否します。拒否時の主なエラーコードは次のとおりです（全一覧は [エラー](client.md#エラー)）。

- `invalid_argument`: 未知のボタン名、値域外、形式不正
- `unsupported_input`: 接続中の機器が未対応の入力
- `command_limit_exceeded`: 展開後命令数が上限を超過
- `queue_full`: 他の予約による予約枠不足

## 予約・照会・取消・停止

### 起動を指定した入力

再起動後の IOTA に以前の入力や後始末が届くのを防ぐには、操作を始める前に `status` で取得した `instance_id` を、最初の入力から最後の `stop` まで使います。対象は HTTP の `act`（MCP では `act_and_observe`）、`dispatch`、`poll`、`cancel`、`cancel_all`、`stop` です。HTTP の本文または MCP のツール引数の最上位に指定します。

| 操作 | 引数の例 |
|---|---|
| 予約 | `{"instance_id":"8cf2","commands":[{"replace":{"buttons":["A"]}}]}` |
| 個別取消 | `{"instance_id":"8cf2","request_id":"8cf2-r17"}` |
| 全停止 | `{"instance_id":"8cf2"}` |

`instance_id` を省略すると起動を照合しません。指定時は空でない文字列が必要です。JSON をデコードした文字列を、空白や大文字小文字も含めて完全一致で比較します。

引数の型、命令の組み合わせ、設定上の上限などを検査してから、機器状態や予約の空き枠、履歴を調べる前に起動を照合します。不一致なら `409 instance_mismatch` を返します。未知の予約 ID でも待機せず、入力、予約、取消、解除、付随する撮影を行いません。条件を外したり、新しい ID に差し替えたりして自動再送しないでください。以前の要求の実行結果や実機での解除は、この拒否からは判断できません。

条件を省略しても、操作を受け付けた起動の ID が HTTP の 200 応答では最上位の `instance_id`、MCP では `_meta.instance_id` に入ります。照会と個別取消では予約を登録した起動を指します。送信失敗や取消で終了した入力の結果、取消 0 件、未接続での停止成功も同じです。

同じ起動内での機器の切り替えや、他のクライアントによる操作は検出できません。`stop` の作用範囲はその起動の全クライアントです。

### `dispatch`・`poll`・`act` の動作

- `dispatch`: 操作列を予約し、サーバー発行の `request_id` と確定した `start_us` を返します（HTTP の例は `{"instance_id":"8cf2","request_id":"8cf2-r17","start_us":5000000}`）。再起動で予約 ID は無効になります。
- `poll`: `{"request_id": "8cf2-r17", "wait_us": 100000}` のように指定し、終了または待機満了まで待ちます（`wait_us` 省略・`0` は即時）。完了履歴は終了順に `limits.history` 件まで保持し、期限外や同期要求の照会は `request_not_found` になります。
- `act`: 同じ結果を完了まで無期限に待って返し、再照会用には保存しません。HTTP 接続を閉じても予約は消えません。

入力スレッドは新着要求と Windows 高精度タイマーを待ち、QPC を読み直して予定時刻到達後にのみ送信します。`sent_us` はフレームを組み立てて最初の書き込みを呼ぶ直前の QPC 時刻（mock は成功返却直前）で、書き込み完了分だけ送信順に記録します。ゲーム機側での受信や画面反映の時刻は含みません。

```json
{"instance_id":"8cf2","request_id":"8cf2-r17","start_us":5000000,"status":"running","total":4,"sent":1,"sent_us":[5000120],"reason":null}
```

### 取消と停止の違い

| 操作 | 現在の押下状態 | 未送信の予約 | 備考 |
|---|---|---|---|
| `replace: {}` | 全解除 | 維持 | 通常の操作命令として実行 |
| `cancel` | 維持（解除予約も消える） | 指定 `request_id` のみ取消 | 同期要求は対象外。完了済みは既存結果を返却 |
| `cancel_all` | 維持 | 全クライアントの全予約を取消 | `cancelled` は取り消した要求数。予約枠不要 |
| `stop` | 全解除（接続中のみ送信） | 全クライアントの全予約を取消 | 予約枠不要。`cancelled: 0` でも全解除。未接続時も成功（`cancelled: 0`）。接続は維持 |

### 終了理由（`reason`）と送信失敗時の挙動

`reason` は実行中と正常完了時は `null`、取消・失敗時は `code` と人向けの `detail` を返します。既知の `code` は `cancel`、`cancel_all`、`stop`、`disconnect`、`shutdown`、`device_lost`（待機中のポート異常検出）、`write_failed`（送信失敗）です。未知の `code` も受け取れるようにし、判断には `status` と `sent` を使ってください。

送信失敗時の例です（失敗した命令の試行時刻は活動記録の `execution` にのみ残ります）。

```json
{"instance_id":"8cf2","request_id":"8cf2-r17","start_us":5000000,"status":"failed","total":4,"sent":2,"sent_us":[5000120,5080040],"reason":{"code":"write_failed","detail":"書き込みに失敗しました"}}
```

- 送信失敗時は、失敗を起こした要求と既に一部送信済みの他要求が `failed`、未開始の要求が `cancelled` になります。全予約を破棄し、ニュートラル送信を試みて入力機器を切断します（映像・音声は継続）。
- 送信待ちに余裕がある間は約 250 ms ごとにポート状態を確認します。異常検出または明示切断時は未完了要求をすべて `cancelled` にして切断します。
- 自動再接続は行いません。原因を確認してから明示的に再接続してください。
