# IOTA

Windows 11 x64 と Linux（glibc 2.35 以上、x86_64 / Arm64）向けのゲーム I/O プロキシです。PC に接続したゲーム機の入力と映像・音声を管理し、外部プログラム向けの HTTP API と AI クライアント向けの MCP から操作・観測できるようにします。

- **HTTP API**: `/api/v1/` 配下で提供します。同一 PC の単調増加時計を使った時刻指定入力、静止画取得、H.264 / H.265 映像（fragmented MP4）と PCM 音声の連続配信に対応します。
- **MCP**: `/mcp` で全 13 ツールを提供します。画面の静止画観測に加え、途中撮影を伴う同期操作や、非同期操作の予約・照会・取消・停止に対応します。

## 配布版の入手と起動

[GitHub Releases](https://github.com/niart120/Project_Iota/releases) の Windows x64 用 ZIP または Linux 用 tar.gz と対応する SHA-256 を使います。Linux の実機 I/O は Experimental です。

動作環境、Ponkan 使用時のドライバー準備、初回起動手順は [配布用起動ガイド](README.dist.md) を参照してください。配布物では直下の `README.md` として同梱します。

### 模擬機器でのクイックスタート

`iota.exe` のあるフォルダで、模擬機器 `mock` を使って実機なしで動作を確認できます。

```powershell
& {
    'video = "mock"', 'audio = "mock"', 'input = "mock"' |
        Out-File mock.toml -Encoding utf8 -NoClobber
    if ($?) { .\iota.exe --config mock.toml }
}
```

別の PowerShell から状態照会、静止画取得、入力停止を行います。終了はサーバー側のコンソールで `Ctrl+C` を実行します。

```powershell
$base = "http://127.0.0.1:10740/api/v1"
$opts = @{ Method = "Post"; ContentType = "application/json"; Body = "{}" }
Invoke-RestMethod @opts "$base/status"
Invoke-WebRequest @opts -UseBasicParsing "$base/video/observe" -OutFile frame.png
Invoke-RestMethod @opts "$base/input/stop"
```

MCP の Streamable HTTP URL は `http://127.0.0.1:10740/mcp` です。実機を使う場合は [設定例](iota.example.toml) をコピーして接続先を記述し、`--config` で指定します。

## 注意事項

- `127.0.0.1` のみで待ち受けますが認証機能はありません。同一 PC 上の他クライアントと機器・押下状態・予約を共有するため、外部公開しないでください。
- 入力機器は接続した時点で全解除フレームを送信します。ポートと通信方式を確認してから指定してください。

## クライアント開発

**HTTP API と MCP ツールは安定化期間中です。** `/api/v1` と `/mcp` のまま破壊的変更を行うことがあります。更新前にリリースノートと [互換性とバージョン](docs/client.md#互換性とバージョン) を確認してください。

実装手順、JSON 規則、エラー対処は [クライアント開発ガイド](docs/client.md) を参照してください。IOTA 本体のバージョン、OpenAPI の `info.version` で示す HTTP API のバージョン、MCP プロトコル版は別々に管理します。

- 機械可読定義
  - HTTP API: [OpenAPI 3.1 定義](docs/openapi.json)
  - MCP: [MCP ツール定義](docs/mcp-tools.json)
- 詳細仕様
  - [正式リリース版の HTTP API リファレンス](https://niart120.github.io/Project_Iota/)
  - [入力 API と送信規則](docs/input.md)
  - [映像・音声と Ponkan](docs/media.md)
  - [Windows の映像・録音デバイス](docs/windows.md)
  - [起動設定・終了・ログ](docs/settings.md)

## ドキュメント

### 利用者・クライアント開発向け

配布物に同梱するドキュメントです。

| ドキュメント | 内容 |
|---|---|
| [配布用起動ガイド](README.dist.md) | 動作環境、初回起動手順、同梱物、トラブルシューティング。配布物では直下の `README.md` として同梱 |
| [iota.example.toml](iota.example.toml) | 全既定値とコメント付きの設定例 |
| [起動設定・終了・ログ](docs/settings.md) | TOML 設定項目、複数プロセス運用、終了処理、ログ照合 |
| [クライアント開発ガイド](docs/client.md) | HTTP / MCP 共通ルール、実装例、応答の読み方、エラーと互換性 |
| [入力 API と送信規則](docs/input.md) | シリアル接続、`patch`・`replace` による操作列、時刻指定、予約・取消・停止 |
| [映像・音声と Ponkan](docs/media.md) | 連続配信の受信例、PCM 形式、静止画取得、Ponkan 共有、解放待ち |
| [Windows の映像・録音デバイス](docs/windows.md) | Media Foundation カメラ・WASAPI 録音の指定方法、取得方式、切断時の挙動 |
| [OpenAPI 3.1](docs/openapi.json) / [MCP ツール定義](docs/mcp-tools.json) | 外部契約の機械可読定義 |

### 設計・検証・開発者向け

リポジトリで管理する開発・仕様・検証向けドキュメントです。

| ドキュメント | 内容 |
|---|---|
| [開発・ビルドガイド](CONTRIBUTING.md) | ソースからのビルド、品質検査、契約定義の生成、配布物の梱包・検査、模擬負荷試験、PR の進め方 |
| [製品要求](docs/requirements.md) | 製品範囲と設定可能な既定値の一覧 |
| [機器管理・時計・入力制御](docs/io.md) | 機器所有、サーバー時計、入力実行モデルの要求 |
| [外部インターフェースと映像・音声](docs/interfaces.md) | HTTP / MCP 公開範囲、静止画、連続配信の要求 |
| [運用・記録・受入条件](docs/operations.md) | 配布・終了・記録の要求、受入条件 |
| [アーキテクチャと設計判断](docs/architecture.md) | 起動・終了順序、共有状態の所有、HTTP・MCP 境界、機器解放とバッファ設計 |
| [初回受入と配布時の検証](docs/acceptance-plan.md) | 代表実機・連続運転・生成クライアントの検証手順と判定基準。試験スクリプトは `scripts/` に配置 |
| [検証実績](docs/verification.md) | 実機および模擬機器での検証実績と未検証の範囲 |

## ソースからのビルドと開発

IOTA 本体をソースからビルドして開発・検証する手順は [CONTRIBUTING.md](CONTRIBUTING.md) にまとめています。環境準備、品質検査、OpenAPI・MCP 契約定義の更新、配布物の梱包・検査、模擬負荷試験、プルリクエストの進め方を確認できます。

AI エージェントによる開発時の判断基準やリリース時の版更新手順は [AGENTS.md](AGENTS.md) を参照してください。

## ライセンス

IOTA 本体は MIT License の下で公開しています。著作権表示と全文は [LICENSE](LICENSE) を参照してください。

サードパーティ製クレートはそれぞれのライセンスに従います。配布物に同梱する `third-party/THIRD-PARTY.txt` に各ライセンス本文、著作権表示、および MPL-2.0 対象の無改変ソース取得先と SHA-256 を記載しています。
