# IOTA

Windows 11 x64 向けのゲーム I/O プロキシです。PC に接続したゲーム機の入力と映像・音声を管理し、外部プログラム向けの HTTP API（`/api/v1/`）や AI クライアント向けの MCP（`/mcp`、全 12 ツール）から操作・観測できるようにします。

- **HTTP API（`/api/v1/`）**: 同一 PC の単調増加時計を使った時刻指定入力、静止画取得、非圧縮映像（BGR24）・PCM 音声の連続配信
- **MCP（`/mcp`）**: 画面の静止画観測と入力操作（途中撮影・取消・停止を含む）

## 配布版の入手と起動

GitHub Releases から Windows 用 ZIP を入手し、書き込み可能なフォルダへ展開して `iota.exe` を起動します。実行に Rust や Python は不要です。配布版の既定ポートは ZIP 同梱の `README.md` で確認できます。

動作環境や Ponkan 使用時のドライバー準備、初回起動手順は [配布用起動ガイド](README.dist.md) を参照してください。配布 ZIP 内では直下の `README.md` として同梱されています。

### 模擬機器でのクイックスタート

`iota.exe` のあるフォルダで、模擬機器（`mock`）を使って実機なしで動作を確認できます。

```powershell
& {
    'video = "mock"', 'audio = "mock"', 'input = "mock"' |
        Out-File mock.toml -Encoding utf8 -NoClobber
    if ($?) { .\iota.exe --config mock.toml }
}
```

別の PowerShell から状態照会・静止画取得・入力停止を行います。終了はサーバー側のコンソールで `Ctrl+C` を実行します。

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
- 入力機器は接続した時点で全解除フレームを送信します。COM 番号と通信方式を確認してから指定してください。

## クライアント開発

**HTTP API と MCP ツールは安定化期間中です。** `/api/v1` と `/mcp` のまま破壊的変更を行うことがあります。更新前にリリースノートと[互換性とバージョン](docs/client.md#互換性とバージョン)を確認してください。

実装手順、JSON 規則、エラー対処は [クライアント開発ガイド](docs/client.md) を参照してください。IOTA 本体のバージョン、HTTP API のバージョン（OpenAPI の `info.version`）、MCP プロトコル版は別々に管理します。

- 機械可読定義
  - HTTP API: [OpenAPI 3.1 定義](docs/openapi.json)
  - MCP: [MCP ツール定義](docs/mcp-tools.json)
- 詳細仕様
  - [HTTP API リファレンス（正式リリース版）](https://niart120.github.io/Project_Iota/)
  - [入力 API と送信規則](docs/input.md)
  - [映像・音声と Ponkan](docs/media.md)
  - [Windows の映像・録音デバイス](docs/windows.md)
  - [起動設定・終了・ログ](docs/settings.md)

## ドキュメント

### 利用者・クライアント開発向け（配布対象）

| ドキュメント | 内容 |
|---|---|
| [配布用起動ガイド](README.dist.md) | 動作環境、初回起動手順、同梱物、トラブルシューティング（ZIP 直下 `README.md` 用） |
| [iota.example.toml](iota.example.toml) | 全既定値とコメント付きの設定例 |
| [起動設定・終了・ログ](docs/settings.md) | TOML 設定項目、複数プロセス運用、終了処理、ログ照合 |
| [クライアント開発ガイド](docs/client.md) | HTTP / MCP 共通ルール、実装例、応答の読み方、エラーと互換性 |
| [入力 API と送信規則](docs/input.md) | シリアル接続、操作列（`patch`/`replace`）、時刻指定、予約・取消・停止 |
| [映像・音声と Ponkan](docs/media.md) | 連続配信の受信例、PCM 形式、静止画取得、Ponkan 共有、解放待ち |
| [Windows の映像・録音デバイス](docs/windows.md) | Media Foundation カメラ・WASAPI 録音の指定方法、取得方式、切断時の挙動 |
| [OpenAPI 3.1](docs/openapi.json) / [MCP ツール定義](docs/mcp-tools.json) | 外部契約の機械可読定義 |

### 開発・設計・検証（リポジトリ専用）

| ドキュメント | 内容 |
|---|---|
| [製品要求](docs/requirements.md) | 製品範囲と設定可能な既定値の一覧 |
| [機器管理・時計・入力制御](docs/io.md) | 機器所有、QPC 時計、入力実行モデルの要求 |
| [外部インターフェースと映像・音声](docs/interfaces.md) | HTTP / MCP 公開範囲、静止画、連続配信の要求 |
| [運用・記録・受入条件](docs/operations.md) | 配布・終了・記録の要求、性能目標、受入条件 |
| [アーキテクチャと設計判断](docs/architecture.md) | 起動・終了順序、共有状態の所有、HTTP・MCP 境界、機器解放とバッファ設計 |
| [初回受入と配布時の検証](docs/acceptance-plan.md) | 代表実機・連続運転・生成クライアントの検証手順と判定基準（試験スクリプトは `scripts/`） |
| [検証実績](docs/verification.md) | 実機および模擬機器での検証実績と未検証の範囲 |

## サーバー開発

IOTA 本体をソースからビルド・梱包する手順です。Rust stable（2024 edition、`x86_64-pc-windows-msvc`）、MSVC リンカーおよび Windows SDK（Visual Studio Build Tools 等）が必要です。リポジトリ直下で実行してください。

```powershell
# ビルド・CLI 確認
cargo build --locked --target x86_64-pc-windows-msvc
cargo run --locked -- --help
cargo run --locked -- --version

# 書式・静的解析・テスト
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked

# HTTP / MCP 契約定義の生成（機器接続不要）
cargo test --locked export_contract -- --ignored

# 配布 ZIP とチェックサムの作成（既定の出力先は dist/）
cargo xtask package
$version = ((cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).packages | Where-Object name -eq 'iota-gameio').version
$zip = "dist/iota-v$version-windows-x64.zip"

# 配布 ZIP の展開・起動・模擬機器による HTTP / MCP 検査
cargo xtask verify $zip

# 性能に影響する変更時の模擬負荷試験（新規出力先、150 秒）
cargo soak $zip target/preflight 150
```

製品と開発ツール `xtask` は Cargo ワークスペースと `Cargo.lock` を共有します。通常の `cargo build` と `cargo test` は製品だけを対象にします。

`main` 宛てのプルリクエストでは、[CI](.github/workflows/ci.yml) が Windows x64 で上記の書式・静的解析・テストを実行します。配布物の生成・検査と負荷試験は別途実行します。

`cargo xtask package` は製品を release ビルドし、`iota-v<version>-windows-x64.zip` と `.zip.sha256` を作成します。ファイル名のバージョンは製品の `Cargo.toml` に従います。どちらかがすでにある場合は上書きせず終了します。同じバージョンを再梱包するときは、`cargo xtask package target/candidate` のように別の出力先を指定してください。

`cargo xtask verify` は指定した ZIP 内の EXE を実行します。自分で作成した信頼できる ZIP と、その隣の `.zip.sha256` を使用してください。既定ポート 10740 と設定例のポートを空け、Ctrl+Break を送れる Windows コンソールから実行します。実機の列挙・接続は行いません。検査範囲と追加試験の選び方は [配布時の検証](docs/acceptance-plan.md#完成後の配布時の検証) を参照してください。

`cargo soak` も同じ ZIP とチェックサムを使用します。測定側を release ビルドし、指定秒数の並行負荷をかけます。出力先は試行ごとに新しくしてください。測定条件と記録の読み方は [連続運転の設計](docs/acceptance-plan.md#連続運転の設計) を参照してください。

HTTP や MCP の定義を変更した場合は、`export_contract` で [docs/openapi.json](docs/openapi.json) と [docs/mcp-tools.json](docs/mcp-tools.json) を更新し、差分を確認してから通常の `cargo test --locked` で一致検査を通してください。

## ライセンス

IOTA 本体は MIT License（`Copyright (c) 2026 niart120`）です。全文は [LICENSE](LICENSE) を参照してください。

サードパーティ製クレートはそれぞれのライセンスに従います。配布 ZIP に同梱する `third-party/THIRD-PARTY.txt` に各ライセンス本文・著作権表示および MPL-2.0 対象の無改変ソース取得先・SHA-256 を記載しています。
