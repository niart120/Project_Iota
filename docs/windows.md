# Windows の映像・録音デバイス

Windows 汎用カメラ（Media Foundation）と WASAPI 録音デバイスの指定方法、取得方式、切断時の挙動を説明します。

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

- 接続先の指定には `device` の文字列全体をそのまま使います。同じ表示名の機器が複数ある場合は、対象機器を外した前後で一覧の差分を取って特定してください。
- 映像の識別子は `camera:` に続けて Media Foundation のシンボリックリンクが、録音の識別子は `wasapi:` に続けて Windows 録音エンドポイント ID が入ります。
- TOML に記述するときは、バックスラッシュをそのまま書けるシングルクォート（`'...'`）で囲みます。JSON で送るときは、`ConvertTo-Json` などのシリアライザでエスケープしてください。

表示名に `Elite Go GC313Pro` を含む機器が映像・録音に 1 台ずつある場合の接続・確認・切断の例です。録音先が意図した機器であることを一覧で確認してから実行してください。すでに接続済みの機器を切り替える場合は、先に `disconnect` を呼びます。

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

Windows の「プライバシーとセキュリティ」で、デスクトップアプリによるカメラおよびマイクへのアクセスが許可されているか確認してください。あわせて実行環境の機器アクセス制限や他アプリによる占有も確認し、原因を解消してから明示的に再接続します。

## 取得方式

### 映像（Media Foundation）

- 最初のビデオストリームを使用します。
- [入力形式の列挙](media.md#汎用映像の入力形式)では Media Foundation の YUY2 を `YUYV`、MJPG を `MJPEG`、メモリ上で青から並ぶ RGB24 を `BGR24` と表記します。
- `mode` の条件に合う形式を「`|幅 - 1920| + |高さ - 1080|` が小さい順 → `60 fps` に近い順 → 列挙順」で試し、機器が指定どおりに設定できた形式を採用します。Media Foundation の自動変換は使いません。実際の解像度とフレームレートは `video/format` で確認してください。
- 取得時刻はフレーム到着通知の冒頭で読み取ります。走査線の向きを揃えたうえで、行末の余白を除いた BGR24 に変換します。
- 形式変更通知を伴うフレームは破棄し、出力形式が変わったことを検出した時点で取得を終了します。

### 音声（WASAPI）

- アクティブな録音エンドポイントを共有モードで開きます。
- 形式は Windows のミキサー形式（`GetMixFormat` の戻り値）に従い、整数 PCM（`u8`・`s16le`・`s24le`・`s32le`）および浮動小数点 PCM（`f32le`・`f64le`）を格納幅のまま扱います。
- パケットごとにバッファ取得直後の QPC 時刻を使います。`SILENT` フラグが付いた区間はサンプル組数分の無音データとして扱い、取得できない時間の補完は行いません。

## 停止と解放処理

映像と録音はそれぞれ専用の取得スレッドで機器を所有し、取得待ちの間は最大 20 ms ごとに停止指示を確認します。ドライバー側の初期化・解放・変換にかかる時間はこれに含みません。

- 明示切断（`disconnect`）の待機期限は [解放待ち](media.md#切断と解放待ち) の開始時点から `timeout_us` で数え、内部の解放処理で延長はしません。期限を超過すると `503 release_timeout` を返しますが、バックグラウンドで解放処理自体は継続します。
- 応答が戻らない Windows API 呼び出しやドライバー処理を強制中断する機能はありません。プロセス終了時は [shutdown_us](settings.md) が全工程の待機時間を制限します。
- 取得処理と解放処理の両方が失敗した場合は、最初の `HRESULT` を保持し、終了 API 名と失敗内容を追記します。解放処理だけが失敗した場合もエラーとして扱います。状態照会には、先に発生した取得途絶や解放待ちのタイムアウトが残る場合があります。

COM・Media Foundation・WASAPI の内部的なスレッド境界と解放規約の詳細は、リポジトリの `docs/architecture.md`（Windows 固有処理の境界）を参照してください。
