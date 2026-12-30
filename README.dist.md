# IOTA

Windows 11 x64 と Linux x86_64・Arm64 向けのゲーム I/O プロキシです。PC に接続したゲーム機の入力と映像・音声を管理し、外部プログラムからは HTTP API（`/api/v1/`）、AI クライアントからは MCP（`/mcp`）で利用できます。

## Linux での起動

### 環境と配布物

`uname -m` が `x86_64` なら `linux-x64.tar.gz`、`aarch64` なら `linux-arm64.tar.gz` で終わるファイルを選びます。64 ビットの Raspberry Pi OS は Arm64 です。`getconf GNU_LIBC_VERSION` で glibc 2.35 以上を確認してください。32 ビット環境と musl は対象外です。

起動には `libasound.so.2` が必要です。Ubuntu 22.04・Debian 12 は `sudo apt install libasound2`、Ubuntu 24.04 は `sudo apt install libasound2t64` で導入できます。配布物と対応する `.sha256` を新しいディレクトリに置き、次の手順で照合・展開します。

```sh
sha256sum -c *.tar.gz.sha256 &&
mkdir iota-linux &&
tar -xzf *.tar.gz -C iota-linux &&
cd iota-linux &&
./iota --version
```

### 模擬機器での確認

展開先で起動します。設定なしの `./iota` は全機器が未接続です。次の例は模擬機器だけを指定します。

```sh
printf '%s\n' 'input="mock"' 'video="mock"' 'audio="mock"' > mock.toml
./iota --config mock.toml
```

同じ Linux 環境の別端末で `curl -fsS -H 'Content-Type: application/json' -d '{}' http://127.0.0.1:10740/api/v1/status` を実行し、`os` が `linux`、各系統の `status` が `connected` であることを確認します。MCP は `http://127.0.0.1:10740/mcp` です。サーバーは Ctrl+C または SIGTERM で停止します。WSL2 での模擬検査に USB 転送は不要です。Windows と Linux の時計は直接比較しないでください。

### 実機の接続（Experimental）

- Switch では [USB シリアル](docs/input.md)、[V4L2 と ALSA](docs/media.md) を個別に指定します。例は `input = "ch552:/dev/ttyACM0"`、`video = "v4l2:/dev/video0"`、`audio = "alsa:hw:2,0"` です。番号は環境ごとに異なります。入力は接続時にも全解除を送るため、通信方式と対象を確認してから指定してください。
- `id` と `ls -l /dev/ttyACM0 /dev/video0 /dev/snd/` などで対象の所有グループとアクセス権を確認します。必要な機器への権限は OS の設定で付与します。例は `dialout`、`video`、`audio` です。録音機器を占有しているアプリは終了してください。
- 3DS の映像・音声には [Ponkan 用 D3XX](docs/media.md#事前準備未同梱) と USB 機器のアクセス権が必要です。1 プロセスで使用できる Ponkan は 1 台です。

Linux 直結の実機での連続取得、入力タイミング、抜線後の復旧は未検証です。WSL2・QEMU の試験対象は模擬機器とサーバー動作です。

## Windows の動作環境

| 項目 | 要件 |
|---|---|
| OS | Windows 11 x64 |
| シェル（クイックスタート用） | Windows PowerShell 5.1 または PowerShell 7 |
| OS 機能 | Media Foundation。Windows 11 に標準搭載されていますが、N エディションでは Media Feature Pack が必要です |
| Ponkan 使用時のみ | D3XX x64 ドライバー（1.3.0.10 以降）と対応する x64 版 `FTD3XX.dll`（未同梱） |

## Windows のクイックスタート

模擬機器（`mock`）を使い、実機なしで起動から停止まで確認する手順です。

### 1. フォルダの展開

Windows 用 ZIP と対応する `.zip.sha256` だけを新しいフォルダに置きます。PowerShell の `(Get-FileHash *.zip -Algorithm SHA256).Hash` と `Get-Content *.zip.sha256` の先頭の値が大文字・小文字を除いて一致することを確認します。

`Program Files` のような読み取り専用フォルダを避け、書き込み可能なフォルダ（例: `C:\iota`）に配布 ZIP を展開します。既定のログ出力先 `logs\` に加え、この手順では `mock.toml` と `frame.png` を作成します。

PowerShell を開き、展開先フォルダへ移動します。必要に応じて `--version` で実行ファイルのバージョンを確認できます。

```powershell
cd C:\iota
.\iota.exe --version
```

### 2. 未接続での起動確認

引数なしで `iota.exe` を起動します。`--config` を省略すると、すべての機器が未接続の状態で待ち受けます。

```powershell
.\iota.exe
```

コンソールに `[info] starting 127.0.0.1:10740` が表示されます。確認したら `Ctrl+C` で終了します。正常終了すると `[info] shutdown` が表示されます。

### 3. 模擬機器設定の作成と起動

同じフォルダで `mock.toml` を作成し、`--config` で指定して起動します。`-NoClobber` により既存ファイルの上書きを防ぎます。

```powershell
& {
    'video = "mock"', 'audio = "mock"', 'input = "mock"' |
        Out-File mock.toml -Encoding utf8 -NoClobber
    if ($?) { .\iota.exe --config mock.toml }
}
```

`[info] starting 127.0.0.1:10740` に続いて、入力・映像・音声の接続ログが表示されます。このウィンドウは終了手順まで開いておきます。

### 4. HTTP での動作確認

別の PowerShell を開き、同じフォルダへ移動してから時計・状態照会と静止画取得を実行します。

```powershell
$base = "http://127.0.0.1:10740/api/v1"
$opts = @{ Method = "Post"; ContentType = "application/json"; Body = "{}" }

Invoke-RestMethod @opts "$base/clock"
Invoke-RestMethod @opts "$base/status"
Invoke-WebRequest @opts -UseBasicParsing "$base/video/observe" -OutFile frame.png
```

- `/clock`: `clock` に `QPC`、`now_us` に正の整数が返ります。
- `/status`: `input`・`video`・`audio` の `status` がすべて `connected`、`recording_errors` が空になります。
- `/video/observe`: フォルダ内にテスト画像 `frame.png` が保存されます。

### 5. MCP クライアントの接続（任意）

MCP クライアントを使う場合は、Streamable HTTP の URL に以下を設定します。認証やセッション ID は不要です。

```text
http://127.0.0.1:10740/mcp
```

`status` ツールで 3 系統の接続状態を、`observe` ツールでテスト画像を確認できます。

### 6. 入力停止と終了

2 つ目の PowerShell で入力を停止します。

```powershell
Invoke-RestMethod @opts "$base/input/stop"
```

全予約の取消と全解除が実行され、取り消した要求数（未予約なら `cancelled: 0`）が返ります。最後にサーバー側の PowerShell で `Ctrl+C` を実行して終了します。正常終了すると `[info] shutdown` が表示されます。

実機を使う場合は、[設定例](iota.example.toml) をコピーして接続先を記述し、`--config` で指定します。接続先の調べ方は各ドキュメントを参照してください。

- [入力 API と送信規則](docs/input.md)
- [映像・音声と Ponkan](docs/media.md)
- [Windows の映像・録音デバイス](docs/windows.md)

## 注意事項

HTTP API と MCP ツールは[安定化期間](docs/client.md#互換性とバージョン)にあります。接続先の URL が同じでも、更新後にクライアントの修正が必要になることがあります。更新前にリリースノートの移行案内を確認してください。

- `127.0.0.1` のみで待ち受けますが認証機能はありません。同一 PC 上の他プロセスや他ユーザーからも操作できるため、リバースプロキシ等で外部公開しないでください。
- すべての HTTP・MCP クライアントが同じ機器・押下状態・予約を共有します。`stop` は全クライアントの予約を取り消し、全入力を解除します。
- 入力機器は接続した時点で全解除フレームを送信します。COM 番号と通信方式（`ch552` / `pokecon` / `3ds`）を確認してから指定してください。

## 同梱物とドキュメント

### 配布物のファイル構成

| パス | 内容 |
|---|---|
| `iota.exe` または `iota` | IOTA サーバー本体（Windows または Linux） |
| `README.md` | 本ガイド |
| [LICENSE](LICENSE) | IOTA 本体のライセンス（MIT License） |
| [iota.example.toml](iota.example.toml) | 全既定値とコメント付きの設定例 |
| `docs/` | 設定・クライアント開発・API 定義のドキュメント（下表の 7 ファイル） |
| `third-party/THIRD-PARTY.txt` | サードパーティ製クレートのライセンス本文・著作権表示および MPL-2.0 ソース取得先 |

### 用途別ドキュメント

| 用途 | ドキュメント |
|---|---|
| 設定項目、複数プロセス運用、終了処理、ログ照合 | [起動設定・終了・ログ](docs/settings.md) |
| HTTP / MCP クライアント開発、エラー対処、互換性規則 | [クライアント開発ガイド](docs/client.md) |
| 入力機器の指定、操作列、予約・取消・停止 | [入力 API と送信規則](docs/input.md) |
| 映像・音声ストリーム受信、静止画取得、Ponkan の利用 | [映像・音声と Ponkan](docs/media.md) |
| Windows カメラ（Media Foundation）と WASAPI 録音 | [Windows の映像・録音デバイス](docs/windows.md) |
| HTTP API 定義（OpenAPI 3.1） | [docs/openapi.json](docs/openapi.json) |
| MCP 12 ツール定義 | [docs/mcp-tools.json](docs/mcp-tools.json) |

## トラブルシューティング

| 症状 | 原因と対処 |
|---|---|
| `port 10740: ...` で起動できない | ポート 10740 が他のプロセスで使われています。TOML の `port` に別のポート番号を指定して起動してください。 |
| 入力や予約を今すぐ止めたい | `POST http://127.0.0.1:10740/api/v1/input/stop`（本文 `{}`）または MCP の `stop` を実行すると、全予約の取消と全解除を行います。 |
| 設定ファイル指定時に起動失敗する | stderr に出力された項目名と期待範囲を確認してください。書式誤り、未知の項目、範囲外の値があると起動を拒否します。詳しくは [起動設定・終了・ログ](docs/settings.md) を参照してください。 |
| `mock.toml` やログを書き込めない | 展開先フォルダまたは `log.path` に書き込み権限がありません。書き込み可能なフォルダへ移すか、TOML の `[log]` で出力先を変更してください。 |
| DLL エラーが出る・カメラが開けない | 起動には Windows の Media Foundation が必要です。カメラ・マイクのアクセス拒否（`0x80070005`）は Windows のプライバシー設定を確認してください。詳しくは [Windows の映像・録音デバイス](docs/windows.md) を参照してください。Ponkan を使う場合は x64 の D3XX ドライバーと `FTD3XX.dll` を別途導入してください。手順は [映像・音声と Ponkan](docs/media.md) に記載しています。 |

## ライセンス

### IOTA 本体

MIT License（`Copyright (c) 2026 niart120`）。全文は [LICENSE](LICENSE) を確認してください。

### サードパーティ製ライブラリ

利用しているサードパーティ製クレートのライセンス本文と著作権表示は `third-party/THIRD-PARTY.txt` を確認してください。MPL-2.0 対象クレートの無改変ソースコード取得先（URL および SHA-256）も同ファイルに記載しています。なお、ソースコード本体は同梱していません。
