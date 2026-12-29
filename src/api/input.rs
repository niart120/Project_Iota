use super::extract::{Args, Sequence};
use super::{samples, schema, wire};
use crate::{
    App, Result, ids, input,
    operations::{Cancel, Empty, InputConnect, InputGuard, Poll, Ports},
};
use axum::{Json, extract::State};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn router() -> OpenApiRouter<App> {
    OpenApiRouter::new()
        .routes(routes!(list))
        .routes(routes!(connect))
        .routes(routes!(disconnect))
        .routes(routes!(status))
        .routes(routes!(stop))
        .routes(routes!(cancel_all))
        .routes(routes!(cancel))
        .routes(routes!(poll))
        .routes(routes!(dispatch))
        .routes(routes!(act))
}

/// シリアルポートを列挙する
///
/// ポートを開かずにシリアルポート候補を返す。VID や PID からファームウェアは判定しない。`mock_available` が `true` なら模擬機器にも接続できる。
#[utoipa::path(post, path = "/list", tag = "input", operation_id = "input_list",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "検出したシリアルポートの一覧と模擬機器の利用可否。", body = ref(schema::<Ports>()),
        examples(
            ("usb" = (value = json!(samples::input_list_usb())))
        )), wire::Enumerate)
)]
async fn list(State(s): State<App>, _: Args<Empty>) -> Result<Json<Ports>> {
    s.ports().await.map(Json)
}
/// 入力機器に接続する
///
/// 接続時に全解除フレームを送信する。ポートと通信方式を確認してから実行する。すでに接続済みの場合は、先に `/input/disconnect` を呼ぶ。
#[utoipa::path(post, path = "/connect", tag = "input", operation_id = "input_connect",
    request_body(content = ref(schema::<crate::operations::InputOptions>()),
        examples(
            ("custom_speed" = (value = json!(samples::input_connect_request_custom_speed()))),
            ("mock" = (value = json!({"device":"mock"}))),
            ("serial" = (value = json!({"port":"COM3","protocol":"ch552"})))
        )),
    responses((status = 200, description = "接続後の入力機器の状態。", body = ref(schema::<input::InputStatus>()),
        examples(
            ("mock" = (value = json!(samples::input_connect_mock())))
        )), wire::InputConnect)
)]
async fn connect(
    State(s): State<App>,
    Args(a): Args<InputConnect>,
) -> Result<Json<input::InputStatus>> {
    s.input_connect(a).await.map(Json)
}
/// 入力機器を切断する
///
/// 全予約を取り消し、全解除フレームの送信を試みてから切断する。映像・音声の取得と配信は停止しない。未接続でも成功し、直前の異常状態と `error` を解消する。
#[utoipa::path(post, path = "/disconnect", tag = "input", operation_id = "input_disconnect",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "切断後の入力機器の状態。", body = ref(schema::<input::InputStatus>()),
        examples(
            ("released" = (value = json!(samples::input_disconnect_released())))
        )), wire::InputDisconnect)
)]
async fn disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::InputStatus>> {
    s.input.disconnect().await.map(Json)
}
/// 入力機器の状態と未送信命令数を確認する
///
/// `status` は接続状態を示す。`target` は実効速度を含む接続設定で、再接続時の `/input/connect` にそのまま渡せる。`state.buttons` は押下中のボタンを示し、利用可能な操作は `capabilities` で確認する。未接続時と異常時（`failed`）は `target`・`state`・`capabilities` が `null` になる。
#[utoipa::path(post, path = "/status", tag = "input", operation_id = "input_status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在の入力機器の状態。", body = ref(schema::<input::InputStatus>()),
        examples(
            ("disconnected" = (value = json!(samples::input_disconnect_released()))),
            ("mock" = (value = json!(samples::input_connect_mock())))
        )))
)]
async fn status(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::InputStatus>> {
    s.input.status().await.map(Json)
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(rename = "{T}")]
pub(crate) struct InputResponse<T> {
    /// この操作を受け付けた起動 ID。`/input/poll` と `/input/cancel` では、予約を登録した起動の ID と一致する。
    #[schemars(length(min = 1))]
    instance_id: &'static str,
    #[serde(flatten)]
    result: T,
}

fn reply<T>(result: T) -> Json<InputResponse<T>> {
    Json(InputResponse {
        instance_id: ids::instance(),
        result,
    })
}

/// 全入力を解除して全予約を取り消す
///
/// 全クライアントの予約を取り消し、接続済みであれば `cancelled` が `0` でも全解除フレームを送信する。取消と全解除の間に他の入力は挟まない。未接続でも成功する。接続は維持し、停止後も新しい要求を受け付ける。
#[utoipa::path(post, path = "/stop", tag = "input", operation_id = "input_stop",
    request_body(content = ref(schema::<InputGuard>()), examples(("guarded" = (value = json!({"instance_id":samples::INSTANCE}))), ("unconditional" = (value = json!({}))))),
    responses((status = 200, description = "取り消した要求数と起動 ID。", body = ref(schema::<InputResponse<input::Cancelled>>()),
        examples(
            ("released" = (value = json!({"instance_id":samples::INSTANCE,"cancelled":1})))
        )), wire::Stop)
)]
async fn stop(
    State(s): State<App>,
    Args(guard): Args<InputGuard>,
) -> Result<Json<InputResponse<input::Cancelled>>> {
    s.stop(guard).await.map(reply)
}
/// 全要求の未送信命令を取り消す
///
/// 全クライアントの `act` と `dispatch` の未送信命令を取り消す。`cancelled` は取り消した要求数。自動解除も取り消すため現在の押下は残る。押下も解除する場合は `/input/stop` を使う。
#[utoipa::path(post, path = "/cancel_all", tag = "input", operation_id = "input_cancel_all",
    request_body(content = ref(schema::<InputGuard>()), examples(("guarded" = (value = json!({"instance_id":samples::INSTANCE}))), ("unconditional" = (value = json!({}))))),
    responses((status = 200, description = "取り消した要求数と起動 ID。", body = ref(schema::<InputResponse<input::Cancelled>>()),
        examples(
            ("cancellation" = (value = json!({"instance_id":samples::INSTANCE,"cancelled":1})))
        )), wire::CancelAll)
)]
async fn cancel_all(
    State(s): State<App>,
    Args(guard): Args<InputGuard>,
) -> Result<Json<InputResponse<input::Cancelled>>> {
    s.cancel_all(guard).await.map(reply)
}
/// 指定した要求の未送信命令を取り消す
///
/// `/input/dispatch` が返した `request_id` を指定する。例では A の押下だけが送信済みで、自動解除の取消後も A は押されたままになる。終了済みなら保持中の結果を返す。全入力を解除するには `/input/stop` を使う。
#[utoipa::path(post, path = "/cancel", tag = "input", operation_id = "input_cancel",
    request_body(content = ref(schema::<Cancel>()),
        examples(
            ("cancel" = (value = json!({"instance_id":samples::INSTANCE,"request_id":"b16b6f51c9c14d45bfc960f463a61cc0-r17"})))
        )),
    responses((status = 200, description = "対象要求の取消結果または終了済みの結果。", body = ref(schema::<InputResponse<input::Report>>()),
        examples(
            ("cancelled" = (value = json!(samples::input_cancel_cancelled())))
        )), wire::Lookup)
)]
async fn cancel(
    State(s): State<App>,
    Args(a): Args<Cancel>,
) -> Result<Json<InputResponse<input::Report>>> {
    s.cancel(a).await.map(reply)
}
/// 操作の進捗または終了結果を取得する
///
/// `/input/dispatch` が返した `request_id` を指定する。`wait_us` の省略時と `0` は待たずに現在の状態を返す。待機時間が満了しても操作は継続し、`pending` または `running` なら同じ `request_id` で再照会できる。
///
/// `completed`・`cancelled`・`failed` は終了状態を示す。`sent_us` は送信に成功した各命令の PC 側送信開始時刻。終了結果は終了順に `limits.history` 件まで保持する。
#[utoipa::path(post, path = "/poll", tag = "input", operation_id = "input_poll",
    request_body(content = ref(schema::<Poll>()),
        examples(
            ("wait" = (value = json!(samples::input_poll_request_wait())))
        )),
    responses((status = 200, description = "対象要求の進捗または終了結果。", body = ref(schema::<InputResponse<input::Report>>()),
        examples(
            ("cancelled" = (value = json!(samples::input_cancel_cancelled()))),
            ("completed" = (value = json!(samples::input_poll_completed()))),
            ("failed" = (value = json!(samples::input_poll_failed()))),
            ("running" = (value = json!(samples::input_poll_running())))
        )), wire::Lookup)
)]
async fn poll(
    State(s): State<App>,
    Args(a): Args<Poll>,
) -> Result<Json<InputResponse<input::Report>>> {
    s.poll(a).await.map(reply)
}
/// 操作列を予約して要求 ID を受け取る
///
/// 受付後すぐに `request_id` と開始予定時刻を返す。送信結果は `/input/poll` で確認し、個別取消には `/input/cancel` を使う。
///
/// 各行では `patch`（差分）か `replace`（全置換）のどちらか一方を指定する。全行に `at_us` を指定する絶対時刻指定と、開始予定からの経過時間 `offset_us`（省略時は `0`）を使う相対時刻指定は混在できない。
/// `hold_us` を指定すると、その行の予定時刻を基準に、押下するボタン・中心以外の方向キーとスティック・接触中のタッチ（`[0, 0]` を含む）をまとめて解除する命令を予約する。解除だけの行には指定できない。未対応の操作や予約枠の不足があれば要求全体を拒否する。受付後に通信を切断しても予約は消えない。
///
/// 絶対時刻の例では、`at_us` を `/clock` の現在値をもとに書き換えて使う。相対時刻の例では A を 80 ms 押し、開始から 120 ms 後に B を 80 ms 押す。自動解除を含めて 4 命令に展開される。
#[utoipa::path(post, path = "/dispatch", tag = "input", operation_id = "input_dispatch",
    request_body(content = ref(schema::<input::Request>()),
        examples(
            ("absolute" = (value = json!({"commands":[{"at_us":5000000,"replace":{"buttons":["A"]},"hold_us":80000}]}))),
            ("neutral" = (value = json!({"commands":[{"replace":{}}]}))),
            ("relative" = (value = json!({"commands":[
                {"patch":{"press":["A"]},"hold_us":80000},
                {"offset_us":120000,"patch":{"press":["B"]},"hold_us":80000}
            ]}))),
            ("timed_press" = (value = json!(samples::input_dispatch_request_timed_press())))
        )),
    responses((status = 200, description = "受付結果（要求 ID と開始予定時刻）。", body = ref(schema::<InputResponse<input::Receipt>>()),
        examples(
            ("accepted" = (value = json!(samples::input_dispatch_accepted())))
        )), wire::Submit)
)]
async fn dispatch(
    State(s): State<App>,
    Sequence(a): Sequence,
) -> Result<Json<InputResponse<input::Receipt>>> {
    s.input.dispatch(a).await.map(reply)
}
/// 操作列の実行終了まで待つ
///
/// 待機時間に上限はない。HTTP 200 でも取消や送信失敗があり得るため、`status` と `sent` を必ず確認する。結果は完了履歴に保存せず再照会できないため、個別に照会・取消する場合は `/input/dispatch` を使う。
///
/// 各行では `patch`（差分）か `replace`（全置換）のどちらか一方を指定する。全行に `at_us` を指定する絶対時刻指定と、開始予定からの経過時間 `offset_us`（省略時は `0`）を使う相対時刻指定は混在できない。
/// `hold_us` を指定すると、その行の予定時刻を基準に、押下するボタン・中心以外の方向キーとスティック・接触中のタッチ（`[0, 0]` を含む）をまとめて解除する命令を予約する。解除だけの行には指定できない。未対応の操作や予約枠の不足があれば要求全体を拒否する。受付後に通信を切断しても予約は消えない。
///
/// 例では A の押下と 80 ms 後の自動解除で計 2 命令になる。失敗例では押下の送信だけが成功している。
#[utoipa::path(post, path = "/act", tag = "input", operation_id = "input_act",
    request_body(content = ref(schema::<input::Request>()),
        examples(
            ("timed_press" = (value = json!(samples::input_dispatch_request_timed_press())))
        )),
    responses((status = 200, description = "操作列の実行結果。", body = ref(schema::<InputResponse<input::Report>>()),
        examples(
            ("write_failed" = (value = json!(samples::input_poll_failed()))),
            ("success" = (value = json!(samples::input_poll_completed())))
        )), wire::Submit)
)]
async fn act(
    State(s): State<App>,
    Sequence(a): Sequence,
) -> Result<Json<InputResponse<input::Report>>> {
    let (_, rx) = s.input.submit(a).await?;
    rx.await
        .map(reply)
        .map_err(|e| input::report_error(&s.log, e))
}
