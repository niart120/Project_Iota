use super::extract::{Args, Sequence};
use super::{samples, schema, wire};
use crate::{
    App, Code, Error, Result, ids, input,
    operations::{Cancel, Empty, InputConnect, Poll, Ports},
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
/// ポートを開かずに候補を返す。VID や PID からファームウェアは判定しない。mock_available が true なら模擬入力にも接続できる。
#[utoipa::path(post, path = "/list", tag = "input", operation_id = "input_list",
    request_body(content = ref(schema::<Empty>())),
    responses((status = 200, description = "シリアルポートを列挙する。", body = ref(schema::<Ports>()),
        examples(
            ("usb" = (value = json!(samples::input_list_usb())))
        )), wire::Enumerate)
)]
async fn list(State(s): State<App>, _: Args<Empty>) -> Result<Json<Ports>> {
    s.ports().await.map(Json)
}
/// 入力機器に接続する
///
/// 接続時に全解除を送信する。ポートとファームウェアを確認してから実行する。既に接続している場合は先に input/disconnect を呼ぶ。
#[utoipa::path(post, path = "/connect", tag = "input", operation_id = "input_connect",
    request_body(content = ref(schema::<crate::operations::InputOptions>()),
        examples(
            ("custom_speed" = (value = json!(samples::input_connect_request_custom_speed()))),
            ("mock" = (value = json!({"device":"mock"}))),
            ("serial" = (value = json!({"port":"COM3","protocol":"ch552"})))
        )),
    responses((status = 200, description = "入力機器に接続する。", body = ref(schema::<input::InputStatus>()),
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
/// 入力機器を解放する
///
/// 全予約を取り消し、ニュートラルへの復帰を試みて切断する。映像・音声は停止しない。未接続でも成功し、直前の異常表示を消す。
#[utoipa::path(post, path = "/disconnect", tag = "input", operation_id = "input_disconnect",
    request_body(content = ref(schema::<Empty>())),
    responses((status = 200, description = "入力機器を解放する。", body = ref(schema::<input::InputStatus>()),
        examples(
            ("released" = (value = json!(samples::input_disconnect_released())))
        )), wire::InputDisconnect)
)]
async fn disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::InputStatus>> {
    s.input.disconnect().await.map(Json)
}
/// 現在の入力と残りの命令数を確認する
///
/// status は接続状態。target は実効速度を含む再接続用引数。state.buttons は押下中のボタンを示す。利用可能な操作は capabilities で確認する。未接続時は state と capabilities が null になる。
#[utoipa::path(post, path = "/status", tag = "input", operation_id = "input_status",
    request_body(content = ref(schema::<Empty>())),
    responses((status = 200, description = "現在の入力と残りの命令数を確認する。", body = ref(schema::<input::InputStatus>()),
        examples(
            ("disconnected" = (value = json!(samples::input_disconnect_released()))),
            ("mock" = (value = json!(samples::input_connect_mock())))
        )))
)]
async fn status(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::InputStatus>> {
    s.input.status().await.map(Json)
}
/// 全入力を解除して全予約を取り消す
///
/// 全解除と全取消の間にほかの入力を挟まない。停止後も新しい要求を受け付ける。
#[utoipa::path(post, path = "/stop", tag = "input", operation_id = "input_stop",
    request_body(content = ref(schema::<Empty>())),
    responses((status = 200, description = "全入力を解除して全予約を取り消す。", body = ref(schema::<input::Cancelled>()),
        examples(
            ("released" = (value = json!({"cancelled":1})))
        )), wire::Stop)
)]
async fn stop(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::Cancelled>> {
    s.input.stop().await.map(Json)
}
/// 全要求の未送信命令を取り消す
///
/// 同期操作を含めて全予約を取り消す。現在のボタンやスティックの状態は維持する。
#[utoipa::path(post, path = "/cancel_all", tag = "input", operation_id = "input_cancel_all",
    request_body(content = ref(schema::<Empty>())),
    responses((status = 200, description = "全要求の未送信命令を取り消す。", body = ref(schema::<input::Cancelled>()),
        examples(
            ("cancellation" = (value = json!({"cancelled":1})))
        )))
)]
async fn cancel_all(State(s): State<App>, _: Args<Empty>) -> Result<Json<input::Cancelled>> {
    s.input.cancel_all().await.map(Json)
}
/// 指定した要求の未送信命令を取り消す
///
/// 解除予約も取り消すため、現在の押下は残る。終了済みなら保持中の結果を返す。全入力を解除するには input/stop を使う。
#[utoipa::path(post, path = "/cancel", tag = "input", operation_id = "input_cancel",
    request_body(content = ref(schema::<Cancel>()),
        examples(
            ("cancel" = (value = json!({"request_id":"b16b6f51c9c14d45bfc960f463a61cc0-r17"})))
        )),
    responses((status = 200, description = "指定した要求の未送信命令を取り消す。", body = ref(schema::<input::Report>()),
        examples(
            ("cancelled" = (value = json!(samples::input_cancel_cancelled())))
        )), wire::Lookup)
)]
async fn cancel(State(s): State<App>, Args(a): Args<Cancel>) -> Result<Json<input::Report>> {
    s.input
        .cancel(ids::request_number(&a.request_id)?)
        .await
        .map(Json)
}
/// 操作の進捗または完了結果を取得する
///
/// dispatch の request_id を指定する。既定は即時応答。待機時間が満了した場合もその時点の結果を返す。終了結果は完了順に limits.history 件まで保持する。
#[utoipa::path(post, path = "/poll", tag = "input", operation_id = "input_poll",
    request_body(content = ref(schema::<Poll>()),
        examples(
            ("wait" = (value = json!(samples::input_poll_request_wait())))
        )),
    responses((status = 200, description = "操作の進捗または完了結果を取得する。", body = ref(schema::<input::Report>()),
        examples(
            ("cancelled" = (value = json!(samples::input_cancel_cancelled()))),
            ("completed" = (value = json!(samples::input_poll_completed()))),
            ("failed" = (value = json!(samples::input_poll_failed()))),
            ("running" = (value = json!(samples::input_poll_running())))
        )), wire::Lookup)
)]
async fn poll(State(s): State<App>, Args(a): Args<Poll>) -> Result<Json<input::Report>> {
    s.poll(a).await.map(Json)
}
/// 操作列を予約して ID を受け取る
///
/// 各行で patch（差分）か replace（全置換）を指定する。全行に at_us を指定する絶対列と、開始からの offset_us を使う相対列は混在できない。hold_us は押下などの非中立要素だけの解除を予約する。未対応操作や予約枠不足があれば全体を拒否する。受付後の通信切断で予約は消えない。 受付後すぐに request_id と開始予定時刻を返す。完了の確認は input/poll を使う。
#[utoipa::path(post, path = "/dispatch", tag = "input", operation_id = "input_dispatch",
    request_body(content = ref(schema::<input::Request>()),
        examples(
            ("timed_press" = (value = json!(samples::input_dispatch_request_timed_press())))
        )),
    responses((status = 200, description = "操作列を予約して ID を受け取る。", body = ref(schema::<input::Receipt>()),
        examples(
            ("accepted" = (value = json!(samples::input_dispatch_accepted())))
        )), wire::Submit)
)]
async fn dispatch(State(s): State<App>, Sequence(a): Sequence) -> Result<Json<input::Receipt>> {
    s.input.dispatch(a).await.map(Json)
}
/// 操作列の実行終了まで待つ
///
/// 各行で patch（差分）か replace（全置換）を指定する。全行に at_us を指定する絶対列と、開始からの offset_us を使う相対列は混在できない。hold_us は押下などの非中立要素だけの解除を予約する。未対応操作や予約枠不足があれば全体を拒否する。受付後の通信切断で予約は消えない。 待機上限はない。HTTP 200 でも取消や送信失敗があり得るため status と sent を確認する。同期結果は再照会用に保存しない。
#[utoipa::path(post, path = "/act", tag = "input", operation_id = "input_act",
    request_body(content = ref(schema::<input::Request>()),
        examples(
            ("neutral" = (value = json!({"commands":[{"replace":{}}]}))),
            ("timed_press" = (value = json!(samples::input_dispatch_request_timed_press())))
        )),
    responses((status = 200, description = "操作列の実行終了まで待つ。", body = ref(schema::<input::Report>()),
        examples(
            ("partial_failure" = (value = json!(samples::input_poll_failed()))),
            ("success" = (value = json!(samples::input_poll_completed())))
        )), wire::Submit)
)]
async fn act(State(s): State<App>, Sequence(a): Sequence) -> Result<Json<input::Report>> {
    let (_, rx) = s.input.submit(a).await?;
    rx.await
        .map(Json)
        .map_err(|e| Error::new(Code::Internal, e))
}
