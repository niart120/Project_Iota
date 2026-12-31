use super::arguments::{Args, Dispatch, WithImage};
use super::output::{Candidates, DeviceStatus};
use super::*;
use crate::Result;
use media::Kind::{Audio, Video};
use rmcp::{Json, handler::server::common::schema_for_output, tool, tool_router};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

fn input_reply(value: impl serde::Serialize) -> CallToolResult {
    CallToolResult::structured(json!(value))
        .with_meta(Some(rmcp::object!({"instance_id":ids::instance()}).into()))
}

// 通信が終わったら応答用の待機と撮影だけを破棄する。入力の所有者には通知しない。
async fn while_connected<T>(
    ct: CancellationToken,
    continues_input: bool,
    response: impl Future<Output = Result<T>>,
) -> Result<T> {
    ct.run_until_cancelled(response).await.ok_or_else(|| {
        let detail = if continues_input {
            "通信切断のため応答処理を中断しました。受理済みの入力は継続します"
        } else {
            "通信切断のため応答処理を中断しました"
        };
        Error::new(crate::Code::Cancelled, detail)
    })?
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
enum Channel {
    Input,
    Video,
    Audio,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    #[serde(deserialize_with = "crate::operations::string_enum")]
    #[schemars(with = "Channel")]
    kind: Channel,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Connection {
    Input(#[schemars(with = "InputOptions")] InputConnect),
    Video(VideoConnect),
    Audio(Connect),
}

// rmcp の引数一覧では最上位に全プロパティを示す。
// kind を付加した入力の分岐では Schemars が各枝の additionalProperties を外す。
// mock とシリアル設定の混在は外側で禁止する。
#[derive(schemars::JsonSchema)]
#[allow(dead_code)]
#[schemars(extend("additionalProperties"=false,"if"={"required":["mode"]},"then"={"properties":{"kind":{"const":"video"}}},"not"={"required":["device"],"anyOf":[
 {"required":["port"]},{"required":["protocol"]},{"required":["baud_rate"]}
]}))]
struct ConnectDevice {
    #[schemars(flatten)]
    target: Target,
    #[schemars(flatten)]
    options: InputConnect,
    #[schemars(default,with="media::VideoMode",transform=no_null_default)]
    mode: Option<media::VideoMode>,
    #[schemars(flatten)]
    constraints: Connection,
}
const COMMANDS: &str = r#"commands の規則:
- 各行は patch（差分）か replace（全置換）の一方を指定する。例（A を 100 ms 押す）: {"commands":[{"patch":{"press":["A"]},"hold_us":100000}]}。同時押しで保持時間が同じなら 1 つの press にまとめ、保持時間が違う場合は同時刻の別行にする。{"replace":{}} は全解除だが未実行の予約は残る。
- 時刻・時間は小数点・指数・-0 を使わない整数マイクロ秒。列全体で相対時刻指定か絶対時刻指定のどちらか一方に統一する。相対時刻指定の offset_us は前の命令からの待ち時間ではなく開始予定時刻からの経過時間、絶対時刻指定の at_us は clock と同じサーバー時刻を使う。すでに予定時刻を過ぎている命令は、送信順に従って速やかに送信する。
- hold_us を指定すると、その行の予定時刻に hold_us を加えた時刻に自動解除を予約する。押下するボタン、中心以外の方向キー・スティック、接触中のタッチ（[0, 0] を含む）をまとめて解除する。解除だけの行には指定できない。途中で同じ入力を押し直しても先に登録した解除予約は残り、送信が遅れても後続の予定時刻は変わらない。省略時は別命令や stop で上書き・解除されるまで保持する。sent と total は自動解除を含む基本命令数。
- 対応ボタンとタッチ可否は status の input.capabilities で確認する。未対応の指定は送信前に列全体を拒否する。command_limit_exceeded は自動解除を含めて列を短くし、queue_full は予約の空きを待って予定時刻を見直す。"#;

#[tool_router(vis = "pub(super)")]
impl Iota {
    /// 入力・映像・音声の接続先、対応ボタン、現在の押下状態と未送信の基本命令数、映像・音声の形式、異常内容、設定上限を確認する。操作と予約は全クライアントで共有される。各系統の status が connected なら利用可能。映像・音声が connecting や releasing の場合は少し待って再照会し、failed なら error を確認する。mcp には寸法省略時の既定上限が入る。
    #[tool(
        input_schema = schema::input::<Empty>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true)
    )]
    async fn status(&self, _: Args<Empty>) -> Result<Json<Status>> {
        Ok(Json(self.app.status().await?))
    }

    /// 入力せずに最新の画面を PNG で取得する。成功時は画像だけを返す。寸法と時刻は小数点・指数・-0 を使わない整数で指定する。前回と同じ画像が返ることもある。新しい画像を最大 1 秒待つには after_us を省いて wait_us に 1000000 を指定する（要求時刻より後の画像が届き次第返す）。after_us を指定するとそのサーバー時刻より後の画像を待ち、wait_us 省略時は limits.max_wait_us まで待つ。両方省略すると最新画像を即時返し、wait_us が 0 なら即時判定する。寸法は省略した辺だけ status の mcp の既定値を使うため、大きく撮るには max_width と max_height を両方指定する。入力反映は保証しないため、画面が変わらなければ再入力の前に再観測する。
    #[tool(
        input_schema = schema::input::<schema::ObserveImage>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true)
    )]
    async fn observe(
        &self,
        ct: CancellationToken,
        Args(opts): Args<Observe>,
    ) -> Result<CallToolResult> {
        while_connected(ct, false, async {
            let dims = opts.for_mcp(&self.app.c)?;
            let (img, image_meta) = capture::image(self.app.snapshot(dims, None).await).await?;
            let meta = rmcp::object!({"captures": [{"slot": "latest", "image": image_meta}]});
            Ok(CallToolResult::success(vec![img]).with_meta(Some(meta.into())))
        })
        .await
    }

    #[tool(
        description = format!("非同期で操作列を予約する。長時間の操作や個別取消が必要な場合に使う。受付時に返る request_id を控え、poll で結果を確認する。通信切断後も予約は継続する。個別の取消には cancel、全解除には stop を使う。応答を失った場合は自動再送せず status で押下状態と未送信の基本命令数を確認する。\n{COMMANDS}"),
        input_schema = schema::input::<input::Request>(),
        output_schema = schema_for_output::<input::Receipt>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn dispatch(&self, Dispatch(sequence): Dispatch) -> Result<CallToolResult> {
        self.app.input.dispatch(sequence).await.map(input_reply)
    }

    #[tool(
        description = format!("短い操作を同期実行し、終了を確認してから最新画像を撮る。途中撮影なしの正常完了かつ最終画像取得成功では画像だけを返し、それ以外は構造化結果（input と captures）も返す。構造化結果がある場合は isError が false でも input.status と input.sent を確認する。途中取消では解除予約も消えるため status で押下状態を確認する。操作終了後の新しい画像は待たないため、画面が変わらなくても同じ操作を繰り返さず、まず observe で確認する。途中撮影は capture_offsets_us に開始予定時刻からの経過時間を重複なく昇順で指定する。指定できるのは自動解除を含む最後の送信予定より前に限る。入力の取消・失敗時は未着手の途中枠を飛ばし、最終撮影を試みる。各撮影枠の成否と欠落理由は captures で示す。撮影失敗でも操作は継続する。応答が途切れても自動再送しない。長い操作や途中で取り消したい操作には dispatch を使う。\n{COMMANDS}"),
        input_schema = schema::input::<schema::Act>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn act_and_observe(
        &self,
        ct: CancellationToken,
        action: WithImage<input::Request>,
    ) -> Result<CallToolResult> {
        while_connected(
            ct,
            true,
            capture::act(&self.app, action.request, action.dims),
        )
        .await
    }

    /// dispatch の request_id を指定し、操作の進捗と応答時点の最新画像を取得する。寸法と時間は小数点・指数・-0 を使わない整数で指定する。wait_us は省略時・0 で待たずに返し、1 以上を指定すると操作の終了または待機時間満了まで待ってから画像を取得する。照会が成功しても必ず input.status と input.sent を確認し、pending または running なら同じ request_id で再照会する。completed は全命令の送信完了を示す。failed や cancelled でも送信済みの命令があり得る。画像の枠名 latest は応答時点の最新画像で、操作実行中でも返る。操作完了時点の画像は保持していないため、完了後の照会でも応答時点の最新画像が返る。captures[0].ok が false のときは画像を取得できていないが、入力は再送しない。
    #[tool(
        input_schema = schema::input::<schema::PollImage>(),
        output_schema = schema_for_output::<output::PollResult>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true)
    )]
    async fn poll(&self, ct: CancellationToken, query: WithImage<Poll>) -> Result<CallToolResult> {
        while_connected(ct, false, async {
            let report = self.app.poll(query.request).await?;
            Ok(capture::latest(&self.app, report, query.dims).await)
        })
        .await
    }

    /// dispatch の request_id で未送信命令だけを取り消す。すでに終了済み（completed / cancelled / failed）なら保持中の結果を返す。応答の status と sent で取消結果と送信済み件数を確認する。解除予約も取り消すためボタン・方向・スティック・タッチが残り得る。現在の入力状態は status ツールの input.state で確認し、全解除には stop を使う。
    #[tool(
        input_schema = schema::input::<Cancel>(),
        output_schema = schema_for_output::<output::AsyncProgress>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn cancel(&self, Args(a): Args<Cancel>) -> Result<CallToolResult> {
        let report = self.app.cancel(a).await?;
        let meta = rmcp::object!({"instance_id":ids::instance(),"start_us":report.start_us,"sent_us": report.sent_us});
        Ok(
            CallToolResult::structured(json!(output::AsyncProgress::from(&report)))
                .with_meta(Some(meta.into())),
        )
    }

    /// 全クライアントの全予約を取り消す。cancelled は取り消した要求数。現在の入力状態は維持し、予定されていた解除も消える。押下も解除する場合は stop を使う。
    #[tool(
        input_schema = schema::input::<InputGuard>(),
        output_schema = schema_for_output::<input::Cancelled>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn cancel_all(&self, Args(guard): Args<InputGuard>) -> Result<CallToolResult> {
        self.app.cancel_all(guard).await.map(input_reply)
    }

    /// 全クライアントの全予約を取り消し、全入力を同時に解除する。接続は維持し、直後から新しい操作を受け付ける。cancelled は取り消した要求数。0 でも接続済みであれば全解除を送る。他のクライアントによる直後の入力は防げない。
    #[tool(
        input_schema = schema::input::<InputGuard>(),
        output_schema = schema_for_output::<input::Cancelled>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn stop(&self, Args(guard): Args<InputGuard>) -> Result<CallToolResult> {
        self.app.stop(guard).await.map(input_reply)
    }

    /// この PC の単調増加時計の現在値 now_us を整数マイクロ秒で返す。start_us・at_us・after_us と同じ基準を使い、現実の日時とは関係しない。
    #[tool(
        input_schema = schema::input::<Empty>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    fn clock(&self, _: Args<Empty>) -> Json<Clock> {
        Json(clock())
    }

    /// 指定した系統の kind と機器候補一覧 devices を返す。入力は Windows で COM ポート、Linux は USB シリアルポートだけを返し、通信方式は判定しないため推測して試さない。映像・音声では表示名 name と接続用識別子 device を区別し、列挙失敗は warnings で確認する。
    #[tool(
        input_schema = schema::input::<Target>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true)
    )]
    async fn list_devices(
        &self,
        ct: CancellationToken,
        Args(target): Args<Target>,
    ) -> Result<Json<Candidates>> {
        while_connected(ct, false, async {
            Ok(Json(match target.kind {
                Channel::Input => Candidates::Input(self.app.ports().await?),
                Channel::Video => Candidates::Video(self.app.devices(Video).await?),
                Channel::Audio => Candidates::Audio(self.app.devices(Audio).await?),
            }))
        })
        .await
    }

    /// 未接続の汎用映像機器を一時的に開き、接続時の mode に使えるネイティブ形式を返す。Windows は YUYV、NV12、MJPEG、BGR24、Linux はこれらと RGB24 に対応する。device は list_devices の値。mock と Ponkan は対象外。
    #[tool(input_schema=schema::input::<Connect>(),annotations(read_only_hint=true, destructive_hint=false,idempotent_hint=true,open_world_hint=true))]
    async fn list_video_modes(
        &self,
        ct: CancellationToken,
        Args(target): Args<Connect>,
    ) -> Result<Json<media::VideoModes>> {
        while_connected(ct, false, self.app.video_modes(target))
            .await
            .map(Json)
    }

    /// 汎用映像では list_video_modes の候補から mode の全項目または一部を指定できる。未接続の系統を接続し、kind と接続状態を返す。入力は接続直後に全解除フレームを送信するため、確認済みの port と protocol のみ指定する。baud_rate 省略時は 3ds が 115200、他は 9600。映像・音声は list_devices の device を渡す。模擬機器は起動設定で許可された場合のみ device に mock を指定する。例: {"kind":"input","port":"COM8","protocol":"ch552"}、{"kind":"video","device":"mock"}。例のポートを推測で使わない。接続先を変える場合は先に disconnect_device を使う。
    #[tool(
        input_schema = schema::input::<ConnectDevice>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn connect_device(&self, Args(target): Args<Connection>) -> Result<Json<DeviceStatus>> {
        Ok(Json(match target {
            Connection::Input(a) => DeviceStatus::Input(self.app.input_connect(a).await?),
            Connection::Video(a) => DeviceStatus::Video(self.app.video_connect(a).await?),
            Connection::Audio(a) => DeviceStatus::Audio(self.app.media_connect(Audio, a).await?),
        }))
    }

    /// 指定した系統を全クライアントから切断し、kind と切断後の状態を返す。未接続でも成功し、異常状態と error を解消する。入力は全予約を取り消し全解除する。同じ入力先に戻すには切断前に status の input.target を控え、connect_device の kind と同じ階層に展開する。映像・音声の切断はその配信を終了するが、入力予約は残る。同じ Ponkan のもう一方が利用中なら機器の接続を維持する。解放待ちが期限を超えた場合は状態を確認し、自動で再試行しない。
    #[tool(
        input_schema = schema::input::<Target>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn disconnect_device(&self, Args(target): Args<Target>) -> Result<Json<DeviceStatus>> {
        Ok(Json(match target.kind {
            Channel::Input => DeviceStatus::Input(self.app.input.disconnect().await?),
            Channel::Video => DeviceStatus::Video(self.app.media.disconnect(Video).await?),
            Channel::Audio => DeviceStatus::Audio(self.app.media.disconnect(Audio).await?),
        }))
    }
}

#[test]
fn serial_connection_uses_the_input_tag() {
    let request = json!({"kind":"input","port":"COM3","protocol":"3ds","baud_rate":115200});
    assert!(matches!(
        args::<Connection>(request),
        Ok(Connection::Input(_))
    ));
    assert!(args::<Connection>(json!({"kind":{"input":null},"device":"mock"})).is_err());
}

#[tokio::test]
async fn cancelling_observe_or_poll_only_stops_that_waiter() {
    use std::time::Duration;
    let (app, _, input_worker) = crate::tests::fixture();
    crate::connect(&app).await;
    let iota = Iota { app };
    let args = json!({"start_us":i64::MAX,"commands":[{"replace":{}}]});
    let seq = input::Request::parse(&args, false, iota.app.c.max_commands).unwrap();
    let receipt = iota.app.input.dispatch(seq).await.unwrap();

    let observe_ct = CancellationToken::new();
    let poll_ct = CancellationToken::new();
    let mut observe = std::pin::pin!(iota.observe(
        observe_ct.clone(),
        Args(Observe {
            after_us: Some(i64::MAX),
            ..Observe::default()
        })
    ));
    let mut poll = std::pin::pin!(iota.poll(
        poll_ct.clone(),
        WithImage {
            request: Poll {
                instance_id: Some(ids::instance().into()),
                request_id: ids::request(receipt.request_id),
                wait_us: Some(30_000_000)
            },
            dims: Observe::default(),
        }
    ));
    assert!(futures_util::poll!(&mut observe).is_pending());
    assert!(futures_util::poll!(&mut poll).is_pending());
    observe_ct.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), observe)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, crate::Code::Cancelled);
    assert!(futures_util::poll!(&mut poll).is_pending());
    poll_ct.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), poll)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, crate::Code::Cancelled);
    let report = iota.app.input.poll(receipt.request_id, 0).await.unwrap();
    assert_eq!(report.status, input::Status::Pending);
    assert_eq!(input_worker.begin_shutdown().await.unwrap().cancelled, 1);
    iota.app.media.shutdown_all().await.unwrap();
}
