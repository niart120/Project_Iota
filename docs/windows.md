# Windows の映像・録音デバイス

Windows 汎用カメラ（Media Foundation）と WASAPI 録音デバイスの指定方法、取得方式、解放処理の仕様を説明します。

## 機器の指定と接続

`POST /api/v1/video/list` と `POST /api/v1/audio/list` に `{}` を送り、`devices` 配列の `name`（表示名）と `device`（接続用識別子）を確認します。

```powershell
$base = 'http://127.0.0.1:10740/api/v1'
$opts = @{ Method = 'Post'; ContentType = 'application/json' }
$video = (Invoke-RestMethod @opts "$base/video/list" -Body '{}').devices
$audio = (Invoke-RestMethod @opts "$base/audio/list" -Body '{}').devices
$video | Format-List
$audio | Format-List
```

- 接続先の照合には `device` の文字列全体を使います。同じ表示名の機器がある場合は、対象を外した前後で一覧の差分を取ってください。
- 映像の識別子は `camera:` + Media Foundation のシンボリックリンク、録音は `wasapi:` + Windows 録音エンドポイント ID です。
- TOML に書くときはバックスラッシュをそのまま書けるシングルクォート（`'...'`）で囲みます。JSON はライブラリ（`ConvertTo-Json` など）でエスケープしてください。

表示名に `Elite Go GC313Pro` を含む機器が映像・録音に 1 台ずつある場合の接続・確認・切断例です（録音先が意図した機器か一覧で確認してから実行します。接続済みの機器を切り替えるときは先に `disconnect` を呼びます）。

```powershell
$v = @($video | Where-Object name -Like '*Elite Go GC313Pro*')
$a = @($audio | Where-Object name -Like '*Elite Go GC313Pro*')
if ($v.Count -ne 1 -or $a.Count -ne 1) { throw '候補を一意に特定できません' }

Invoke-RestMethod @opts "$base/video/connect" -Body (@{ device = $v[0].device } | ConvertTo-Json)
Invoke-RestMethod @opts "$base/audio/connect" -Body (@{ device = $a[0].device } | ConvertTo-Json)
Invoke-RestMethod @opts "$base/video/format" -Body '{}'
Invoke-RestMethod @opts "$base/audio/format" -Body '{}'
Invoke-RestMethod @opts "$base/audio/disconnect" -Body '{}'
Invoke-RestMethod @opts "$base/video/disconnect" -Body '{}'
```

### アクセス拒否（`0x80070005`）

Windows の「プライバシーとセキュリティ」で、デスクトップアプリ向けのカメラ・マイクアクセスが許可されているか確認してください。あわせて実行環境の機器アクセス制限や他アプリによる占有も確認し、原因を解消してから明示的に再接続します。

## 取得方式

映像と録音は各専用スレッドで COM を初期化し、取得終了まで機器を所有します。取得待ちの間は最大 20 ms ごとに停止指示を確認します（ドライバーの初期化・解放・変換の時間は含みません）。

### 映像（Media Foundation）

- 最初のビデオストリームを使用します。
- 機器が提示する形式を「`|幅 - 1920| + |高さ - 1080|` が小さい順 → `60 fps` に近い順 → 列挙順」で試し、[Source Reader の映像処理](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-source-reader-enable-advanced-video-processing)で RGB32 に変換できた形式を採用します。実際の形式は `video/format` で確認してください。
- 取得時刻は非同期 `OnReadSample` 呼び出しの冒頭で読みます。[走査線の間隔](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-mt-default-stride-attribute)を確認して上下の向きを揃え、行末余白と未使用バイトを除いた BGR24 を渡します。
- 形式変更通知を伴う標本は使わず、再照会で出力形式の変化を検出したら取得を終了します。

### 音声（WASAPI）

- アクティブな録音エンドポイントを共有モードで開きます。
- 形式は `GetMixFormat` の戻り値に従い、整数 PCM（`u8`、`s16le`、`s24le`、`s32le`）と浮動小数点（`f32le`、`f64le`）を格納幅で扱います。
- パケットごとに `GetBuffer` 直後の QPC 時刻を使います。`SILENT` フラグがある場合は標本数分を無音として扱い、取得できない時間の補完は行いません。

## 停止と解放処理

取得と列挙はそれぞれの専用スレッド内で完結します。[CoInitializeEx](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-coinitializeex) は MTA を指定し、`S_FALSE` を含む成功 1 回につき同じスレッドで [CoUninitialize](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-couninitialize) を 1 回呼びます。[MFStartup](https://learn.microsoft.com/en-us/windows/win32/api/mfapi/nf-mfapi-mfstartup) と `MFShutdown` も専用スレッドで対応させ、MF のワークキューからは呼びません。

### カメラ

- [ActivateObject](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imfactivate-activateobject) が成功した時点で終了責任を引き受けます。Source Reader に [MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-source-reader-disconnect-mediasource-on-shutdown) を指定し、Reader 破棄後に取得側が `ShutdownObject` を 1 回呼びます（Reader 作成や形式設定の失敗時も同様）。
- 映像コピーで成功した [Lock2DSize](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imf2dbuffer2-lock2dsize) または [Lock](https://learn.microsoft.com/en-us/windows/win32/api/mfobjects/nf-mfobjects-imfmediabuffer-lock) に対応する解除を行います。
- 未完了の `ReadSample` は最大 1 件です。停止が読み取り通知に先行した場合は未着の標本を待たず、後から届いた標本もコピーしません。停止処理から Source Reader へ追加の操作は要求しません。
- [コールバックは別スレッドで動き得る](https://learn.microsoft.com/en-us/windows/win32/api/mfreadwrite/nn-mfreadwrite-imfsourcereadercallback)ため、コピー中は状態ロックを保持しません。読み取り通知が既に始まっている場合は、進行中のコピーとバッファ解除の完了を待って結果を回収します。Reader とメディアソースの破棄後は、コールバックの最後の COM 参照が解放されるまで最長 `timeout_us` 待ち、解放中に届いた読み取りエラーも回収します（停止に伴う通常の取消は失敗に数えません）。

### 録音

- [GetService で取得した IAudioCaptureClient](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-iaudiocaptureclient) は取得スレッド上で解放します。
- [GetBuffer と ReleaseBuffer](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudiocaptureclient-getbuffer) は同じスレッドで交互に呼び、フレーム数 `0` のときは `ReleaseBuffer` を省きます。パケットは配信処理へ渡す前に返却します。
- `Start` が成功した場合に限り、待機や取得の失敗時も `Stop` を試みます。録音用イベントはクライアント解放後に閉じます。

### エラーと待機期限

- 明示切断の期限は [解放待ち](media.md#切断と解放待ち) の開始から数え、内部の解放処理では延長しません。期限満了時は失敗として解放処理を続けます。戻らない Windows API 呼び出しを強制中断する機能はありません。プロセス終了時は [shutdown_us](settings.md) が全工程を制限します。
- 取得処理と解放処理の両方が失敗しても最初の `HRESULT` を保ち、終了 API 名と失敗内容を追記します。解放処理だけの失敗も成功にはしません。panic の巻き戻し時は解放を試みますが、二次エラーの報告は保証しません。
