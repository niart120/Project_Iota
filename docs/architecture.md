# IOTA アーキテクチャと設計判断

本書は IOTA の保守担当者向けに、現行実装の構造、共有状態の所有者と並行実行の境界、変更時に守るべき不変条件とその理由をまとめます。外部契約や利用手順の詳細は [製品要求](requirements.md)・[クライアント開発ガイド](client.md)・[入力 API](input.md)・[映像・音声と Ponkan](media.md)・[Windows の映像・録音デバイス](windows.md)・[起動設定・終了・ログ](settings.md) を参照してください。

## 全体構成と所有者の境界

IOTA は単一のプロセス内で、Tokio ランタイム上の HTTP / MCP サーバーと、同期 I/O を担う専用 OS スレッド群を組み合わせて動作します。各資源の所有者を 1 か所に絞り、非同期タスクが機器やファイルを直接ロックしない構造にしています。

| 領域 | 主なモジュール | 所有者・実行コンテキスト | 守るべき性質 |
|---|---|---|---|
| 起動・終了制御 | [src/main.rs](../src/main.rs)、[src/shutdown.rs](../src/shutdown.rs) | メインスレッド + 監視スレッド（`Watchdog`） | 入力解除を最優先し、ランタイム破棄まで全体期限 `shutdown_us` を監視する |
| HTTP / MCP 経路 | [src/api.rs](../src/api.rs)、[src/mcp.rs](../src/mcp.rs)、[src/socket.rs](../src/socket.rs) | Tokio タスク | 両経路が `Arc<Server>` を共有し、MCP から HTTP へ折り返さない |
| 共通操作・観測 | [src/operations.rs](../src/operations.rs)、[src/observation.rs](../src/observation.rs) | Tokio タスク（変換のみ `spawn_blocking`） | 引数検証・エラー分類・観測記録を HTTP と MCP で揃える |
| 入力実行 | [src/input.rs](../src/input.rs)、[src/input/worker.rs](../src/input/worker.rs)、[src/input/wait.rs](../src/input/wait.rs) | 専用の入力 OS スレッド（1 本） | シリアルポート・押下状態・予約キューを単一スレッドが所有する |
| 映像・音声取得 | [src/media.rs](../src/media.rs)、[src/media/source.rs](../src/media/source.rs)、[src/media/track.rs](../src/media/track.rs) | 物理接続ごとの取得 OS スレッド | 取得スレッドはネットワーク書き込みを待たず、世代単位でバッファを破棄する |
| 機器列挙 | [src/listing.rs](../src/listing.rs) | 系統ごとの一時 OS スレッド | 呼び出し元が離脱しても先行 OS 呼び出しを共有し、多重起動しない |
| 記録・画像保存 | [src/log.rs](../src/log.rs)、[src/log/writer.rs](../src/log/writer.rs) | 専用の記録 OS スレッド + stderr 専用スレッド | 非同期キューで応答を待たせず、出力先ごとの障害や stderr 停滞を他へ波及させない |

## 起動と終了の順序

### 起動順序

[src/main.rs](../src/main.rs) は以下の順序で初期化を進めます。

1. **設定検証**: `Config::load` で TOML 全体（型・範囲・整合性）を検証し、不正があればポート待受や機器接続より前に終了コード `1` で終了します（[src/config.rs](../src/config.rs)）。
2. **終了通知と待受の準備**: Tokio ランタイムを起動し、Windows では `Ctrl+C` と `Ctrl+Break`、Linux では `SIGINT` と `SIGTERM` を機器接続より先に登録します（[src/shutdown.rs](../src/shutdown.rs)）。続いて `127.0.0.1:<port>` をバインドします。
3. **共有状態の構築**: 記録スレッド（`Log::start`）と入力スレッド（`Input::start`）を起動します。`Input::start` は通常操作用の `Input` と、終了依頼専用の `InputWorker` を分けて返します。HTTP / MCP で共有する `App`（`Arc<Server>`）には `Input` のみを渡し、`InputWorker` は終了制御タスク（`supervise`）だけが所有します。
4. **起動時自動接続と待受開始**: `serve` タスク内で設定ファイルに指定された機器への接続（`connect`）を 1 回だけ試みたあと、`axum::serve` で待受を開始します。機器接続に失敗してもサーバーは起動を続けます。自動接続中に終了通知が届いた場合は `closing` トークンで中断し、待受に入らず終了します。

### 終了順序と期限監視

終了通知または HTTP サーバーの予期しない終了を検知すると、`supervise`（[src/main.rs](../src/main.rs)）は `shutdown_us` を期限として `Watchdog`（[src/shutdown.rs](../src/shutdown.rs)）を起動し、次の順序で終了処理を進めます。

1. **`Stage::Input`**: `InputWorker::begin_shutdown(self)` が共有フラグを立て、イベントで入力スレッドを起こします。同時に `closing` トークンをキャンセルして新規要求の受付を閉じます。入力スレッドは未処理の予約を理由 `shutdown` で取り消し、全解除フレームの送信とポート切断を行います。
2. **`Stage::Media`**: `Media::shutdown_all` が接続枠を回収して全 `Track` を閉じ、監視タスクの追加を止めたうえで、起動中だった全物理接続の解放完了を待ちます。1 つの取得元が失敗しても残りの解放と監視終了まで待ち続けます。
3. **`Stage::Requests`**: 機器解放後に残った期限の半分を `drain_http` の猶予時間とし、処理中の HTTP / MCP 応答の完了を待ちます。猶予を超過した場合は `abort_io` トークンをキャンセルし、ソケット層（[src/socket.rs](../src/socket.rs)）で残存接続の読み書きを強制中断してログ保存の時間を確保します。
4. **`Stage::Logs`**: 終了ログを出してから `App`（`Arc<Server>`）を破棄します。これにより最後の `mpsc::Sender` が閉じ、記録スレッドがキュー残量を書き切って終了します。記録ディレクトリの作成に成功していれば `.finished` 印を作成します。`log::finish` は `spawn_blocking` 上で記録スレッドを `join` します。
5. **`Stage::Runtime`**: Tokio ランタイムを破棄します。

いずれの工程でも全体期限 `shutdown_us` を超過すると、独立した OS スレッド上の `Watchdog` が現在の `Stage` を stderr へ出力し、終了コード `2` でプロセスを終了します。ランタイム破棄時に戻らないブロッキングタスクが残っている場合も、この監視によって確実に終了させます。

## HTTP・MCP 経路と外部契約の境界

### ルーティングとミドルウェア

[src/api.rs](../src/api.rs) は `axum` 上に `/api/v1`（`utoipa-axum` の `OpenApiRouter`）と `/mcp`（`rmcp` の `StreamableHttpService`）を同居させ、同じ `App` を渡します。

- **共通ミドルウェア**（[src/api/middleware.rs](../src/api/middleware.rs)）: 外側から「アクセスログ・API エラー診断記録」「`Cache-Control: no-store` 付与」「終了中拒否と `Host` / `Origin` 検証（`admit`）」の順に適用します。これにより、拒否した要求にも `no-store` が必ず付与され、`log.access` が有効な場合はアクセスログも記録されます。
- **MCP の設定と本文中断**: `rmcp` はセッション ID 不要・JSON 応答モード・最大本文 4 MiB で動作し、対応プロトコル版は `2025-06-18` / `2025-11-25` / `2026-07-28` に限定しています（[src/mcp.rs](../src/mcp.rs)）。受信途中の MCP 要求で終了処理が詰まらないよう、`interruptible_mcp_body` が `closing` 監視付きのストリームで本文を包みます。受信済みのツール処理は中断しません。

### 引数の受理判定とエラー変換

HTTP・MCP ともに、外部の生 JSON を共通の検証経路に通してから内部処理へ渡します。

- **厳密なオブジェクト検証**: `serde` 既定のデシリアライズは `Option<T>` に対する明示 `null` や JSON 配列による順序指定でのデシリアライズを許し、また `rmcp` の `Parameters<T>` や `#[serde(flatten)]` は型エラー時のフィールドパス（JSON Pointer）を失います。これを避けるため、[src/error.rs](../src/error.rs) の `object` で明示 `null` を拒否し、`serde_path_to_error` を使う `decode` で JSON Pointer 付きの `Error` に変換します。
- **HTTP の抽出器**（[src/api/extract.rs](../src/api/extract.rs)）: `POST` はクエリ文字列を禁止し、`Content-Type` を `application/json` に限定します。本文読込中は `closing` を監視します。`FrameRequest` は `#[serde(flatten)]` を使わず `format` を先に取り出してから `Observe` を検証することで、`pointer` を保持しています。
- **MCP の抽出器**（[src/mcp/arguments.rs](../src/mcp/arguments.rs)）: `FromContextPart` を独自実装し、`Args<T>`・`Dispatch`・`WithImage<T>` で HTTP と同じ検証を通します。引数抽出失敗も実行時失敗も [src/mcp.rs](../src/mcp.rs) の `call_tool` で同じ `Problem` 表現へ揃え、エラー時は `structured_content` を空にして先頭テキストへ `Problem` JSON のみを返します。ただし、受理後の入力失敗など詳細結果を返す `act_and_observe` は除きます。
- **エラー分類の統一**: [src/error.rs](../src/error.rs) の `Code` が HTTP ステータス・`urn:iota:<code>`・日本語タイトルを一元管理します。HTTP は `IntoResponse` で `application/problem+json` を返すと同時に `Response` の extensions へ `Error` を載せ、ミドルウェア側で本文を読み直さずに診断ログへ記録します。

入力操作は [`ids::check_instance`](../src/ids.rs) で起動 ID を照合します。操作列は `Request::prepare` の末尾、照会と個別取消は要求 ID の解決前、一括取消と全停止は入力スレッドへの送信前に判定します。起動 ID はプロセス内で不変であり、予約や履歴も同じプロセス内で完結します。このため予約ごとに ID を複製せず、HTTP の応答と MCP の `_meta` を組み立てるときに `ids::instance()` を参照します。

### 契約定義の生成と照合

外部契約の機械可読定義は、手書きせずコードから生成してテストで一致を強制します。

- **OpenAPI 3.1**: [src/contract.rs](../src/contract.rs) で `utoipa` / `utoipa-axum` からパス・メソッド・説明を集め、`schemars`（Draft 2020-12）のシリアライズ用・デシリアライズ用設定から生成した `components.schemas` を合成して [docs/openapi.json](openapi.json) に出力します。入出力で同名の型を共有する場合はスキーマの完全一致を `assert_eq!` で検査します。`published_openapi_is_current` テストがリポジトリのファイルとの一致を毎回検証します。
- **MCP ツール定義**: [src/tests.rs](../src/tests.rs) で、`rmcp` のツールルーター（[src/mcp/tools.rs](../src/mcp/tools.rs)・[src/mcp/schema.rs](../src/mcp/schema.rs)）に対して対応 3 プロトコル版で実際に `tools/list` を呼び出した結果を [docs/mcp-tools.json](mcp-tools.json) と照合します。
- 定義を更新するときは `cargo test --locked export_contract -- --ignored` で両ファイルを書き出し、通常テストで一致を確認します。

## 単調時計・入力実行・途中撮影の境界

### 単調時計

[src/clock.rs](../src/clock.rs) は Windows の `QueryPerformanceFrequency`（`LazyLock` による初回参照時に 1 回取得）と `QueryPerformanceCounter` を用い、`(ticks * 1_000_000) / hz` を `i128` 経由で `i64` マイクロ秒に切り捨てて返します。Linux では `CLOCK_MONOTONIC` の秒とナノ秒をマイクロ秒に切り捨てます。同じ OS と時刻名前空間で時計の原点を共有します。

### 入力スレッドと予約順

[src/input/worker.rs](../src/input/worker.rs) は 1 本の専用 OS スレッドを起動し、シリアルポート・現在の押下状態 `State`・予約キュー・実行中/完了済みジョブをすべて `Scheduler`（[src/input.rs](../src/input.rs)）内に閉じ込めます。要求タスクは `mpsc::Sender<Task>` でクロージャを送り、`oneshot` で結果を受け取るため、機器ロックの競合が起きません。

- **高分解能待機**: [src/input/wait.rs](../src/input/wait.rs) は Windows の自動リセットイベント（新着要求・終了通知）と `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` タイマーを `WaitForMultipleObjects` で同時に待ちます。タイマーの相対時間は待機直前の QPC から計算し、起床後の送信可否は必ず QPC を読み直して判定するため、予定時刻より早く送信しません。[Linux の待機](../src/input/wait_linux.rs) は条件変数を使います。キューが空になってから待機開始までに届く通知もフラグで保持し、起床後は同じ送信判定を通します。
- **予約キューの順序**: `BTreeMap<(i64, u64, usize), Command>` のキーを `(予定時刻, 受付連番, 要求内展開順)` とすることで、予定時刻順・同時刻の受付順・展開順を一意に保証します。
- **保持・解除・停止**: 状態はコントローラー全体で 1 つです。`hold_us` は展開時に解除命令を追加するだけで、現在状態に期限を持ちません。`stop` は結果通知より先に全解除フレームの送信を行い、全予約を取り消します。接続は維持します。
- **送信失敗と生存確認異常**: 送信失敗（`write_failed`）では、失敗を起こした要求とすでに一部送信済みの他要求が `failed`、未開始の要求が `cancelled` になります。250 ms ごとの生存確認異常（`device_lost`）では、一部送信済みを含む未完了の要求をすべて `cancelled` とします。いずれの場合も 1 回だけ全解除フレームの送信を試みてポートを切断します。

### 操作受付と実行完了の分離、途中撮影と取消

入力の受付と完了通知は分離しています。

- **同期と非同期**: 非同期（`dispatch`）は `Scheduler` 内の `watch::Sender<Report>` で進捗を更新し、完了時に `saved`（上限 `history` 件、完了順 `VecDeque` で追い出し）へ移します。同期（`act` / `act_and_observe`）は `oneshot::Sender<Report>` に最終結果だけを送り、完了履歴へは残しません。`poll` の待機中に履歴から追い出されても、取得済みの `watch::Receiver` から最終結果を読めます。
- **途中撮影の待機と取消優先**: [src/mcp/capture.rs](../src/mcp/capture.rs) の `act_and_observe` は入力スレッドに撮影を持ち込まず、`Receipt` と `oneshot::Receiver<Report>` を受け取って非同期タスク側で途中枠を待ちます。各枠の待機（`wait_for_slot`）では、予定時刻到達後に `rx.try_recv()` を先に確認し、タイマー到達と入力取消が重なった場合も未着手の枠を誤撮影せず `capture_skipped` にします。
- **画像参照の固定と変換**: 各撮影枠は確保時点で `Server::snapshot`（[src/observation.rs](../src/observation.rs)）を呼び、`Frame`（`Bytes` の参照カウント共有）を固定してから `JoinQueue` 上で縮小・PNG 化（`spawn_blocking`）を並行実行します。これにより入力取消後も確保済み画像を返せ、変換失敗はその枠だけに閉じます。
- **通信切断の影響範囲**: クライアントの通信切断や JSON-RPC の取消通知で、受理済みの入力予約は取り消しません。一方、`observe` / `act_and_observe` / `poll` のタスクがドロップされると待機と未着手の撮影は止まります。すでに記録キューへ渡した画像保存は取り消されません。

## 映像・音声の独立性、Ponkan 共有、OS 固有処理

### 接続管理と物理接続の共有

[src/media.rs](../src/media.rs) の `Slots`（`Mutex` 保護）が映像・音声の 2 系統の接続枠を管理し、[src/media/source.rs](../src/media/source.rs) の `Source`（物理接続）と [src/media/track.rs](../src/media/track.rs) の `Track`（1 世代の配信）に責務を分けます。

- **Ponkan の排他**: 1 プロセスにつき 1 台です。映像・音声の一覧と接続準備に使う D3XX 列挙だけを `ponkan_scan` で直列化します。一覧はこのロックを取得してから `Slots` を確認し、予約中・接続中はその識別子を返し、解放中は Ponkan の候補を返しません。OS 呼び出し中は `Slots` を保持しません。
- **予約と共有判定**: 接続予約（`Slots::reserve`）はロック下で両系統を確認します。同一識別子の Ponkan が他方の系統で稼働中かつ未終了であれば、既存の `Source` に新しい `Track` を追加し（`Source::attach`）、取得スレッドは増やしません。`mock` や一般機器は識別子が同じでも共有しません。
- **系統の独立性**: 映像・音声・入力はそれぞれ独立した論理状態（入力の `Scheduler` と映像・音声の各 `Track`）を持ちます。通常機器では物理的な取得スレッドも系統ごとに独立していますが、同一 Ponkan を映像・音声で併用する場合は 1 本の取得スレッド（`Source`）を共有します。片側の取得途絶や明示切断で他方の系統を止めず、Ponkan の片系統だけを切断した場合はその `Track` を閉じて即座に切断完了を返し、他方が使う物理接続を維持します。ただし共通の USB 取得処理が異常終了したときは両系統の `Track` を閉じます。
- **解放待ちと再接続保護**: 最後の利用系統を切断するときだけ、対象セッションに解放期限 `release_by`（`timeout_us`）を記録し、取得スレッドの終了通知（`watch`）を待ちます。重複切断は同じ期限と結果を共有します。期限超過時は `release_timeout` を返しますが、取得スレッドが実際に機器を手放すまで `Source::releasing()` が真のままとなり、同じ系統への再接続や別の Ponkan への切り替えを `device_releasing` で防ぎます。
- **機器列挙の共有**: [src/listing.rs](../src/listing.rs) は系統ごとに進行中の列挙スレッドの `watch::Receiver` を保持し、複数要求やタイムアウト後の再要求で OS 列挙を多重起動しません。映像・音声の列挙スレッドは `Weak<Log>` のみを持ち、OS 呼び出しが長引いてもサーバー終了時のログ回収を妨げません。
- **映像形式列挙の排他**: [src/media/modes.rs](../src/media/modes.rs) は両 OS で機器を一時的に開きます。対象の識別子と列挙処理を接続予約と同じロックで管理し、取得スレッドと同じ機器を二重に開きません。呼び出し側の待機が終わっても列挙中の機器は解放まで保持します。

### 汎用映像の復号・色変換

Windows と Linux は取得時に [共通処理](../src/media/convert.rs) で [入力形式](media.md#汎用映像の入力形式) から BGR24 を生成し、最新の静止画を保持します。YUYV と NV12 の色行列・量子化範囲は Windows では `MF_MT_YUV_MATRIX` と `MF_MT_VIDEO_NOMINAL_RANGE`、Linux では `VIDIOC_G_FMT` の `ycbcr_enc` と `quantization` から読み取ります。

### Linux の取得スレッド

[V4L2](../src/media/v4l2.rs) は `linuxvideo` の単一プレーンストリームと mmap バッファを、[ALSA](../src/media/alsa_capture.rs) は `alsa` の録音用 PCM を各系統の取得スレッドで所有します。待機は最長 20 ms ごとに停止を調べ、読み取りは非ブロッキングで行います。ドライバーの初期化・解放を含む処理全体の期限は共通の世代監視で扱います。

### Windows 固有処理の境界

Windows API（Media Foundation・WASAPI・COM・D3XX）の呼び出しは、[src/media/win.rs](../src/media/win.rs)・[src/media/camera.rs](../src/media/camera.rs)・[src/media/wasapi.rs](../src/media/wasapi.rs)・[src/media/ponkan.rs](../src/media/ponkan.rs) の各専用スレッド内に閉じ込めています。取得と列挙はそれぞれの専用スレッド内で完結させます。

- **COM / MF のスレッド完結**: `win::with_mta` が専用スレッド上で [CoInitializeEx](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-coinitializeex)（MTA 指定）を呼び、`S_FALSE` を含む成功 1 回につき同じスレッドで `scopeguard::defer!` による [CoUninitialize](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-couninitialize) を 1 回対応させます。[MFStartup](https://learn.microsoft.com/en-us/windows/win32/api/mfapi/nf-mfapi-mfstartup) と `MFShutdown` も専用スレッド内で対応させ、Media Foundation のワークキューからは呼びません。
- **確実な解放とエラー結合**: `win::with_cleanup` は `scopeguard::guard` を用いて、正常終了時は解放 API の結果を回収し、解放処理だけの失敗も成功にはしません。取得処理と解放処理の両方が失敗しても最初の `HRESULT` を保持したまま終了 API 名と失敗内容を追記する（`win::finish`）ことで、原因の隠蔽を防いでいます。`panic` の巻き戻し時も解放を試みますが、二次エラーの報告は保証しません。
- **カメラ（Media Foundation）の所有と解放**:
  - [ActivateObject](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imfactivate-activateobject) が成功した時点で終了責任を引き受けます。Source Reader に [MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-source-reader-disconnect-mediasource-on-shutdown) を指定し、Reader の破棄後に取得側が `ShutdownObject` を 1 回呼びます。Reader 作成や形式設定の失敗時も同様です。
  - Source Reader の自動変換を無効にし、指定したネイティブ形式と確定した形式を照合します。[走査線の間隔](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-mt-default-stride-attribute) を確認して上下の向きを揃えます。映像の取得時刻は `OnReadSample` の冒頭で読み取ります。形式変更通知を伴うフレームは破棄し、出力形式を再照会して従来の形式と異なる場合に取得を終了します。映像コピーで成功した [Lock2DSize](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imf2dbuffer2-lock2dsize) または [Lock](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imfmediabuffer-lock) に対応する解除を必ず行います。
  - 未完了の `ReadSample` は最大 1 件に制限します。停止が読み取り通知に先行した場合は未着のフレームを待たず、後から届いたフレームもコピーしません。停止処理から Source Reader へ追加の操作は要求しません。
  - [コールバックは別スレッドで動き得る](https://learn.microsoft.com/en-us/windows/win32/api/mfreadwrite/nn-mfreadwrite-imfsourcereadercallback)ため、画像コピー中は状態ロックを保持しません。読み取り通知がすでに始まっている場合は、進行中のコピーとバッファ解除の完了を待って結果を回収します。Reader とメディアソースの破棄後は、コールバックの最後の COM 参照が解放されるまで最長 `timeout_us` 待ち、解放中に届いた読み取りエラーも回収します。停止に伴う通常の取消は失敗に数えません。
- **録音（WASAPI）の所有と解放**:
  - [GetService で取得した IAudioCaptureClient](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-iaudiocaptureclient) は取得スレッド上で解放します。PCM の形式は `GetMixFormat` の `wBitsPerSample` が示す格納幅で判定します。
  - [GetBuffer と ReleaseBuffer](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudiocaptureclient-getbuffer) は同じスレッドで交互に呼び、サンプル組数が `0` のときは `ReleaseBuffer` を省きます。パケットは配信処理へ渡す前に返却します。
  - `Start` が成功した場合に限り、待機や取得の失敗時も `Stop` を試みます。録音用イベントはクライアント解放後に閉じます。

## バッファ寿命・送信停滞・記録の責務

### 映像・音声バッファの寿命

[src/media/track.rs](../src/media/track.rs) の `Track` は、1 回の接続世代（`generation`）に紐づく形式とバッファを保持します。切断・取得途絶・異常時に `Track::close` が `Buffer` を丸ごと破棄し、`changed` チャネルで待機中の静止画観測・ストリーム配信・接続完了待ちを終了させ、`stopped`（`CancellationToken`）で圧縮処理と途絶監視タスク（`watch_timeout`）へ終了を通知します。再接続は新しい `Track` と `generation` を作るため、古い受信者が次世代のデータを受け取ることはありません。

- **映像バッファ**: 最新の BGR24 画像を静止画用に保持します。Windows の YUYV・NV12（偶数寸法）は静止画を公開してから、購読中だけ同じ入力を I420 に変換します。YUYV は上下 2 行の色差を平均し、NV12 は色差を U・V 面に分離します。変換中は静止画のロックを解放し、Media Foundation のバッファを返す前に配信用の画素を所有します。フルレンジの YUYV・NV12 を H.265 に圧縮する場合は、圧縮側で配信用の I420 だけをリミテッドレンジに変換します。他の入力では圧縮側で最新の BGR24 を I420 に変換します。
- **映像配信**: [配信処理](../src/media/video_stream.rs) は接続世代ごとに最初の購読で圧縮を起動し、最後の購読が終わると停止します。moq-video のハードウェアエンコーダーで H.264 または H.265 に圧縮し、moq-mux で断片化します。Windows では [MFT の選択](../vendor/README.md) を行います。圧縮前は最新 1 枚、圧縮後は共有の 4 断片を保持します。途中参加時はキーフレームを要求し、遅れて断片を失った受信者は次のキーフレームまで読み飛ばします。
- **音声バッファ**: 音声パケットは全受信者で共有する `VecDeque<(u64, Bytes)>` に、先頭バイト位置を付けて格納します。[Pcm::capacity](../src/media/pcm.rs) は `audio_buffer_us × rate / 1_000_000` から保持できるサンプル組数を計算します（最小 1 組）。容量を超えた場合は、`Bytes::slice` を使って古いデータから破棄します。受信者は各自のバイト位置カーソルを持ち、バッファの破棄位置に追い抜かれた遅い受信者だけが最古の残存位置へ進みます。

### 遅い受信と書き込み停滞の区別

[src/socket.rs](../src/socket.rs) は `TcpListener` と `TcpStream` を独自ラッパー `Local` / `Socket` で包み、以下の 2 つの責務を担っています。

1. **送信停滞の検出**: `poll_write` と `poll_write_vectored` が `Poll::Pending` を返している間だけ `timeout_us` のタイマーを進め、1 バイトでも書き込めればタイマーをリセットします。期限に達すると `TimedOut` でその接続だけを切断します。
2. **終了時の読み書き中断**: `drain_http` の猶予超過時に `abort_io` が発火すると、ソケットが書き込み可能であっても `ConnectionAborted` を返して接続を閉じます。

`tower-http` のタイムアウト層や `axum` の `tap_io` ではなくソケット層を独自実装している理由は 2 つあります。第 1 に、上位の本文タイムアウトでは「取得元から次のフレームが来ない時間（取得途絶）」と「クライアントの受信停滞（TCP 書き込み待ち）」を区別できないためです。第 2 に、HTTP チャンク応答で Hyper が使うベクタ書き込み（`is_write_vectored` / `poll_write_vectored`）をそのまま `TcpStream` へ転送し、コピーとシステムコール回数を抑えるためです。また、映像 1 枚の MP4 断片は分割せず 1 回の `yield` で渡すことで、通常負荷での CPU 負荷と配信遅延を抑えています。なお、サーバー側のソケット設定変更や、制御と配信での Tokio ランタイム分離はいずれも計測で安定した改善が見られなかったため、既定設定と共有ランタイム構成を維持しています。

### 活動記録と診断ログの責務

[src/log.rs](../src/log.rs) と [src/log/writer.rs](../src/log/writer.rs) は、診断ログ・アクセスログ・活動記録・画像保存を単一の非同期チャネル（`mpsc::channel`、上限なし）と専用書き込みスレッドで処理します。最初の記録を受け取ると、記録スレッドはさらに `stderr` 出力専用のチャネルを作成して別スレッドを起動し、コンソール出力のパイプが停滞してもファイル保存や失敗状態の更新を妨げない構成にしています。

- **応答経路からの分離**: 各機能は確定した事実を型付きの `Record` としてキューへ渡すだけで、JSONL への直列化、RAW 静止画の PNG 変換、ファイル I/O、ローテーションはすべて記録スレッド側で行います。応答用 PNG の圧縮には `Fast` を使い、記録スレッドで RAW 静止画を PNG に変換するときは `Balanced` を使います。診断レベルが無効なときはメッセージ文字列の組み立てを省き、必要な外部 ID 生成も `std::fmt::from_fn` で遅延させています。
- **障害の隔離**: 出力先（`diagnostics` / `access` / `events` / `images` / `stderr`）ごとに失敗状態を独立管理し、ある出力先が書き込みに失敗してもその出力先だけを停止して `recording_errors` に記録し、ゲーム I/O と他の記録を継続します。
- **終了と安全な整理**: 記録スレッド自体は `mpsc::Sender` を持たないため、全送信元（`App`）の破棄で確実に終了します。すべての出力ファイルを閉じたあと、記録ディレクトリの作成に成功している場合に限って `.finished` を作成し、`.finished` を持つ終了済みディレクトリ内の `diagnostics*.jsonl` と `access*.jsonl` だけを自動整理の対象とすることで、稼働中の他プロセスや活動記録・画像を保護します。最後に `stderr` 出力チャネルを閉じて専用スレッドを回収します。
