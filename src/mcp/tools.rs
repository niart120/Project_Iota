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
    Video(Connect),
    Audio(Connect),
}

// rmcp の引数一覧では最上位に全プロパティを示す。
// kind を付加した入力の分岐では Schemars が各枝の additionalProperties を外す。
// mock とシリアル設定の混在は外側で禁止する。
#[derive(schemars::JsonSchema)]
#[allow(dead_code)]
#[schemars(extend("additionalProperties"=false,"not"={"required":["device"],"anyOf":[
 {"required":["port"]},{"required":["protocol"]},{"required":["baud_rate"]}
]}))]
struct ConnectDevice {
    #[schemars(flatten)]
    target: Target,
    #[schemars(flatten)]
    options: InputConnect,
    #[schemars(flatten)]
    constraints: Connection,
}
const COMMANDS: &str = r#"commands は空でない操作列。各行は patch（差分）か replace（全置換）の一方。A を100ms押す例 {"commands":[{"patch":{"press":["A"]},"hold_us":100000}]}。同時押しで保持時間が同じなら一つの press にまとめる。保持時間が違う場合は同時刻の別行にして順に送る。{"patch":{"release":["A"],"press":["B"]}} で A を離し B を押す。同じ行で同じボタンを重複指定しない。{"replace":{"buttons":["X"]}} は X だけを押し、{"replace":{}} は全解除。予約は残る。
時刻・時間は整数マイクロ秒。小数点・指数は使わずゼロは 0。相対列では start_us（省略時は受付時刻）からの offset_us を各行に指定する。省略は 0、前の命令からの待ち時間ではない。絶対列では全行に clock と同じ QPC の at_us を指定し、offset_us を使わない。開始は最小の at_us。start_us でそれ以前の時刻にもできる。過去の予定はすぐ実行する。
hold_us はその行の予定時刻からの保持時間。押下、中心以外の方向・スティック、接触だけを一度に解除する。解除だけの行には付けない。途中で押し直しても解除される。省略すると上書きまで保持する。sent と total は自動解除を含む送信命令数。
left/right は [x,y] 各 -100～100、右と下が正。touch は下画面左上から [0～319,0～239]、[] で離す。対応ボタンとタッチの有無は status の input.capabilities で確認。未対応の指定は列全体を送信前に拒否する。command_limit_exceeded は自動解除を含めて列を短くする。queue_full は予約の空きを待ち、予定時刻を見直す。"#;

#[tool_router(vis = "pub(super)")]
impl Iota {
    /// 初めに入力・映像・音声の接続先、対応ボタン、現在の押下と予約数、配信形式、異常、設定上限を確認する。操作と予約は全クライアントで共有される。各系統の status が connected なら利用可能。映像・音声の connecting と releasing では待って再照会する。failed なら error を確認する。mcp は省略した辺の既定寸法。
    #[tool(
        input_schema = schema::input::<Empty>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true)
    )]
    async fn status(&self, _: Args<Empty>) -> Result<Json<Status>> {
        Ok(Json(self.app.status().await?))
    }

    /// 入力せず最新の画面を PNG で見る。成功時は画像だけを返す。寸法と時刻は小数点・指数なしの整数で、ゼロは 0 と書く。前回と同じ画像も返る。新しい画像を最大1秒待つには after_us を省いて wait_us=1000000 を指定する。寸法も併用できる。要求時刻より後の画像が届き次第返す。after_us 指定時はその QPC 時刻より後が条件で、wait_us は省略で上限。両方省略なら最新、wait_us が 0 なら即時判定。寸法は省略した辺だけ status の mcp の既定値を使う。大きく取得する場合は max_width と max_height を両方指定する。入力反映は保証しない。画面が変わらなければ再入力の前に再観測する。
    #[tool(
        input_schema = schema::input::<Observe>(),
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
        description = format!("非同期で操作列を予約する。長時間の操作や個別取消が必要な場合に使う。受付時に返る request_id を保存し poll で結果を確認する。通信切断後も続く。個別の取消は cancel、全解除は stop。応答を失った場合は自動再送せず status で押下と予約数を確認する。\n{COMMANDS}"),
        input_schema = schema::input::<input::Request>(),
        output_schema = schema_for_output::<input::Receipt>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn dispatch(&self, Dispatch(sequence): Dispatch) -> Result<CallToolResult> {
        self.app.input.dispatch(sequence).await.map(input_reply)
    }

    #[tool(
        description = format!("短い操作を同期実行し、終了を確認してから最新画像を撮る。途中撮影なしの正常完了は画像だけを返す。詳細結果がある場合は isError が false でも input.status と input.sent を確認する。途中取消では解除予約も消えるため status で押下を確認する。新しいフレームは待たない。画面が変わらなくても同じ操作を繰り返さず、まず observe で確認する。途中撮影は capture_offsets_us に開始予定からの経過時間を重複なく昇順で指定する。自動解除を含む最後の送信予定より前に限る。入力取消・失敗時は未着手の途中枠を飛ばし、最終撮影を試みる。欠落した枠は captures で示す。撮影失敗でも操作は継続する。応答が途切れても自動再送しない。長い操作や途中で取り消したい操作には dispatch を使う。\n{COMMANDS}"),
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

    /// dispatch の request_id で進捗と照会応答時の画像を取得する。寸法と時間は小数点・指数なしの整数で、ゼロは 0 と書く。wait_us は省略・0 で即時、指定時は終了か時間満了まで待つ。照会成功時も input.status と input.sent を確認する。pending/running なら同じ request_id で再照会する。completed は送信完了。failed/cancelled でも送信済みの命令があり得る。画像の枠名 latest は照会時の最新画像で、実行中でも返る。完了時の画像は保存しない。captures[0].ok が false なら画像はなく、入力を再送しない。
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

    /// dispatch の request_id で未送信命令だけを取り消す。完了済みなら既存の結果を返す。status と sent で取消の成否と送信済み件数を確認する。解除の予約も取り消すため、ボタン、方向、スティック、タッチが残り得る。status の input.state で確認する。全解除には stop を使う。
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

    /// 全クライアントの全予約を取り消し、全入力を同時に解除する。接続は維持し、直後から新しい操作を受け付ける。cancelled は取り消した要求数。0 でも接続中なら全解除を送る。他のクライアントによる直後の入力は防げない。
    #[tool(
        input_schema = schema::input::<InputGuard>(),
        output_schema = schema_for_output::<input::Cancelled>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn stop(&self, Args(guard): Args<InputGuard>) -> Result<CallToolResult> {
        self.app.stop(guard).await.map(input_reply)
    }

    /// この PC の単調増加時計 QPC の現在値 now_us を整数マイクロ秒で返す。start_us、at_us や after_us と同じ基準。日時ではない。
    #[tool(
        input_schema = schema::input::<Empty>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    fn clock(&self, _: Args<Empty>) -> Json<Clock> {
        Json(clock())
    }

    /// 指定した系統の kind と候補一覧 devices を返す。入力は検出した COM ポートだけで通信方式は未判定。方式を推測して試さない。映像・音声では表示名 name と識別子 device を区別し、列挙失敗は warnings で確認する。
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

    /// 未接続の系統を接続し、kind と接続状態を返す。入力は接続直後に全解除を送信するため、確認済みの port と protocol のみ指定する。baud_rate 省略時は 3ds が115200、他は9600。映像・音声は list_devices の device を渡す。模擬機器は設定で許可された場合のみ device に mock を指定。例は {"kind":"input","port":"COM8","protocol":"ch552"} と {"kind":"video","device":"mock"}。例のポートを推測で使わない。接続先を変える場合は先に disconnect_device を使う。
    #[tool(
        input_schema = schema::input::<ConnectDevice>(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn connect_device(&self, Args(target): Args<Connection>) -> Result<Json<DeviceStatus>> {
        Ok(Json(match target {
            Connection::Input(a) => DeviceStatus::Input(self.app.input_connect(a).await?),
            Connection::Video(a) => DeviceStatus::Video(self.app.media_connect(Video, a).await?),
            Connection::Audio(a) => DeviceStatus::Audio(self.app.media_connect(Audio, a).await?),
        }))
    }

    /// 指定した系統を全クライアントから切断し、kind と切断後の状態を返す。未接続でも成功し、異常表示を消す。入力は全予約を取り消し全解除する。同じ入力先に戻すには切断前に status の input.target を控え、connect_device の kind と同じ階層に展開する。映像・音声の切断はその配信を終了するが、入力予約は残る。同じ Ponkan のもう一方が利用中なら取得を継続する。解放待ちが期限を超えた場合は状態を確認し、自動で再試行しない。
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
