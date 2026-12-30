# 開発・ビルドガイド

IOTA サーバー本体をソースからビルドし、品質検査、契約定義の更新、配布物の梱包・検証、模擬負荷試験を行うためのガイドです。

## 開発環境とワークスペース構成

リポジトリ直下でコマンドを実行します。開発には次のツールが必要です。

- Rust stable ツールチェーン: 2024 edition、`x86_64-pc-windows-msvc` ターゲット
- MSVC リンカーと Windows SDK: Visual Studio Build Tools などで導入
- Node.js と npm: GitHub Pages 用の API リファレンス HTML をローカルで生成する場合のみ必要

Cargo ワークスペースは製品本体 `iota-gameio` と開発ツール `xtask` で構成し、`Cargo.lock` を共有します。通常の `cargo build` と `cargo test` は製品本体だけを対象にします。`.cargo/config.toml` に `cargo xtask` と `cargo soak` のエイリアス、および Windows 向け CRT 静的リンク設定を定義しています。

## ビルドと品質検査

```powershell
# ビルド・CLI 確認
cargo build --locked --target x86_64-pc-windows-msvc
cargo run --locked -- --help
cargo run --locked -- --version

# 書式・静的解析・テスト
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked
```

`main` 宛てのプルリクエストでは、[CI](.github/workflows/ci.yml) が Windows x64 と Linux x86_64 / Arm64 で書式・静的解析・テストを自動実行します。両 OS で配布ツールまで検査するには `cargo clippy --locked --workspace --all-targets -- -D warnings` と `cargo test --locked --workspace` を実行します。配布物の生成・検査と模擬負荷試験は別途実行します。

## 契約定義と API リファレンスの更新

HTTP API や MCP ツールの定義を変更した場合は、機器接続不要の `export_contract` で [docs/openapi.json](docs/openapi.json) と [docs/mcp-tools.json](docs/mcp-tools.json) を再生成します。

```powershell
cargo test --locked export_contract -- --ignored
```

生成した差分を確認したうえで、通常の `cargo test --locked` を実行して実装と生成物の一致検査を通してください。

GitHub Pages で公開する Redoc ベースの API リファレンス HTML をローカルで確認する場合は、`scripts/docs/` でビルドします。生成物は `target/site/` に出力されます。

```powershell
npm --prefix scripts/docs ci
npm --prefix scripts/docs run build
```

## 配布物の作成・検査と模擬負荷試験

```powershell
# 配布 ZIP とチェックサムの作成。既定の出力先は dist/
cargo xtask package
$version = ((cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).packages | Where-Object name -eq 'iota-gameio').version
$zip = "dist/iota-v$version-windows-x64.zip"

# 配布 ZIP の展開・起動・模擬機器による HTTP / MCP 検査
cargo xtask verify $zip

# 性能に影響する変更時の模擬負荷試験。新規出力先に 150 秒間実行
cargo soak $zip target/preflight 150 --regression
```

### Linux の配布候補の作成と検査

ビルド対象と同じ CPU の環境で、Rust stable、C リンカー、pkg-config、ALSA 開発ファイル（Ubuntu では `sudo apt install build-essential pkg-config libasound2-dev`）、GNU binutils の `readelf` を使います。次の例では空の出力先に Linux x86_64 または Arm64 用の tar.gz と SHA-256 を生成します。実行ファイルが glibc 2.35 より新しいシンボルを要求すると梱包・検査に失敗します。

```bash
cargo xtask package target/candidate
cargo xtask verify target/candidate/iota-*-linux-*.tar.gz
cargo soak target/candidate/iota-*-linux-*.tar.gz target/preflight 150
```

別の CPU 向けに梱包する場合はクロスリンカーを設定し、例として `cargo xtask package target/arm --target aarch64-unknown-linux-gnu` を使います。`verify` と `soak` は実行環境の CPU に対応する配布物を使います。Linux の終了通知は SIGTERM、資源計測には procfs（`smaps_rollup` を含む）が必要です。

### `cargo xtask package`

製品を release ビルドし、`dist/` 配下に OS・CPU に応じた配布物（Windows は `iota-v<version>-windows-x64.zip`、Linux は `iota-v<version>-linux-x64.tar.gz` または `iota-v<version>-linux-arm64.tar.gz`）と `.sha256` を作成します。ファイル名のバージョンはルート `Cargo.toml` の `iota-gameio` に従います。どちらかのファイルがすでにある場合は上書きせず終了するため、同じバージョンを再梱包するときは `cargo xtask package target/candidate` のように別の出力先を指定してください。

### `cargo xtask verify`

指定した配布物の実行ファイルを一時ディレクトリに展開して実行し、模擬機器を使って HTTP API と MCP の基本動作を検証します。自分で作成した信頼できる配布物と、その隣の `.sha256` を使用してください。既定ポート `10740` と設定例のポートを空けます。Windows では `Ctrl+Break` を送れる Windows コンソールから実行します。実機の列挙・接続は行いません。検査範囲と追加試験の選び方は [配布時の検証](docs/acceptance-plan.md#完成後の配布時の検証) を参照してください。

### `cargo soak`

性能に影響する変更時に使います。`cargo xtask verify` と同じ配布物とチェックサムを使い、測定側を release ビルドして指定秒数の並行負荷をかけます。出力先は試行ごとに新しくしてください。開発機の遅延基準で判定する場合は末尾に `--regression` を付けます。省略時も遅延分布は記録し、早期送信や欠落、記録障害を検査します。測定条件と記録の読み方は [連続運転の設計](docs/acceptance-plan.md#連続運転の設計) を参照してください。

## 変更とプルリクエストの進め方

- 明示的な指示がない限り作業ブランチで変更します。コミットメッセージは `type(scope): 日本語の要約` の形式で、末尾に句点を付けません。
- HTTP API や MCP ツールを変更する場合は、[互換性とバージョン](docs/client.md#互換性とバージョン) に従って変更を分類し、破壊的変更の理由・影響・移行方法を PR に記載します。
- 機器なしで再現できる不具合は挙動を検査する回帰テストで押さえ、変更した契約に対応する文書・設定例・テストを揃えます。
- 変更に応じた追加試験と PR への記録内容は [完成後の配布時の検証](docs/acceptance-plan.md#完成後の配布時の検証) を参照してください。
- 要求・設計・受入条件は [README のドキュメント一覧](README.md#ドキュメント)、AI エージェント向けの開発ガイドラインとリリース時の版更新手順は [AGENTS.md](AGENTS.md) を参照してください。
