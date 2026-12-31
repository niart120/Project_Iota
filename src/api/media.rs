use super::{
    extract::{Args, FrameRequest},
    method_error,
};
use super::{samples, schema, wire};
use crate::{
    App, Result, ids, media,
    operations::{Connect, Empty, VideoConnect, invalid},
};
use axum::{
    Json,
    body::Body,
    extract::{Query, State, rejection::QueryRejection},
    response::{IntoResponse, Response},
};
use media::Kind;
use serde::Deserialize;
use utoipa_axum::router::UtoipaMethodRouterExt;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn router() -> OpenApiRouter<App> {
    OpenApiRouter::new()
        .routes(routes!(observe))
        .routes(routes!(video_list))
        .routes(routes!(video_modes))
        .routes(routes!(video_connect))
        .routes(routes!(video_disconnect))
        .routes(routes!(video_status))
        .routes(routes!(video_format))
        .routes(routes!(video_stream).map(|m| m.head(method_error)))
        .routes(routes!(audio_list))
        .routes(routes!(audio_connect))
        .routes(routes!(audio_disconnect))
        .routes(routes!(audio_status))
        .routes(routes!(audio_format))
        .routes(routes!(audio_stream).map(|m| m.head(method_error)))
}

/// 映像の取得元を列挙する
///
/// 表示名 `name` と接続用識別子 `device` の一覧を返す。`warnings` が空でない場合は、一部の取得方式で列挙に失敗し候補が欠けている可能性がある。
#[utoipa::path(post, path = "/video/list", tag = "video", operation_id = "video_list",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "検出した映像の取得元一覧と列挙時の警告。", body = ref(schema::<media::Devices>()),
        examples(
            ("mock" = (value = json!(samples::video_list_mock())))
        )), wire::Enumerate)
)]
async fn video_list(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Devices>> {
    s.devices(Kind::Video).await.map(Json)
}

/// 未接続の汎用映像機器の入力形式を列挙する
///
/// 機器を一時的に開き、解像度・毎秒フレーム数の分数・入力形式名の組を返す。接続時の変換や帯域は保証しない。
#[utoipa::path(post,path="/video/modes",tag="video",operation_id="video_modes",
    request_body(content=ref(schema::<Connect>()),example=json!({"device":"v4l2:/dev/video0"})),
    responses((status=200,description="機器が提示したネイティブ形式のうち、Windows は YUYV、NV12、MJPEG、BGR24、Linux はこれらと RGB24 を返す。",body=ref(schema::<media::VideoModes>()),
        examples(("camera"=(value=json!({"modes":[{"width":1920,"height":1080,"fps":{"numerator":60000,"denominator":1001},"format":"YUYV"}]}))))),wire::Modes)
)]
async fn video_modes(
    State(s): State<App>,
    Args(a): Args<Connect>,
) -> Result<Json<media::VideoModes>> {
    s.video_modes(a).await.map(Json)
}

/// 映像の取得を開始する
///
/// 汎用映像の `mode` は `/video/modes` の候補の一部または全部を指定できる。条件を満たせないときは接続に失敗する。`/video/list` で得た `device` を指定して取得を開始する。すでに接続済みの場合は先に `/video/disconnect` を呼ぶ。異常終了後は明示的に再接続する。
#[utoipa::path(post, path = "/video/connect", tag = "video", operation_id = "video_connect",
    request_body(content = ref(schema::<VideoConnect>()),
        examples(
            ("mock" = (value = json!({"device":"mock"})))
        )),
    responses((status = 200, description = "接続後の映像機器の状態。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("mock" = (value = json!(samples::video_connect_mock())))
        )), wire::MediaConnect)
)]
async fn video_connect(
    State(s): State<App>,
    Args(a): Args<VideoConnect>,
) -> Result<Json<media::Status>> {
    s.video_connect(a).await.map(Json)
}

/// 映像の取得と配信を停止する
///
/// 映像の取得と連続配信を終了する。同じ Ponkan で音声側が取得中であれば機器の接続を維持する。未接続時や異常時でも成功し、直前の異常状態と `error` を解消する。
/// 成功時は切断処理を行った世代の未接続状態を返すため、並行して再接続された可能性がある場合は `/video/status` で最新状態を確認する。解放待ちで取得側が失敗した場合は `device_error`、待機期限を超えた場合は `release_timeout` を返す。
#[utoipa::path(post, path = "/video/disconnect", tag = "video", operation_id = "video_disconnect",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "切断後の映像機器の状態。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("released" = (value = json!(samples::video_disconnect_released())))
        )), wire::Release)
)]
async fn video_disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Status>> {
    s.media.disconnect(Kind::Video).await.map(Json)
}

/// 映像の接続状態を確認する
///
/// `status` で `connecting`（接続処理中）・`connected`（接続済み）・`releasing`（解放中）・`failed`（異常）・`disconnected`（未接続）を区別する。取得停止中は `format` が `null` になり、異常の詳細は `error` に残る。
#[utoipa::path(post, path = "/video/status", tag = "video", operation_id = "video_status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在の映像機器の状態。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("mock" = (value = json!(samples::video_connect_mock())))
        )))
)]
async fn video_status(State(s): State<App>, _: Args<Empty>) -> Json<media::Status> {
    Json(s.media.status(Kind::Video))
}

/// 映像の形式と接続世代を取得する
///
/// 連続配信を開始する前に形式を確認し、`generation` の値を `/video/stream` のクエリに渡す。
#[utoipa::path(post, path = "/video/format", tag = "video", operation_id = "video_format",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在の映像形式と接続世代。", body = ref(schema::<media::Video>()),
        examples(
            ("mock" = (value = json!(samples::video_format_mock())))
        )), wire::DisconnectedError)
)]
async fn video_format(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::StreamFormat>> {
    s.media.format(Kind::Video).map(Json)
}

/// 映像の連続配信を受け取る
///
/// H.264（既定）または H.265 の fragmented MP4。初期化セグメント（ftyp、moov）に続き、キーフレームから映像 1 枚ごとの moof と mdat を送る。各ボックスの長さを読み、HTTP チャンク境界には依存しない。再生時刻は取得時刻に基づく。遅れた場合は次のキーフレームから再開する。
///
/// ハードウェア圧縮を開始できない場合は 503 device_error。正確な画素値は /video/observe の raw で取得する。終了時や 409 format_changed では接続状態と形式を再取得する。
#[utoipa::path(
    get,
    path = "/video/stream",
    tag = "video",
    operation_id = "video_stream",
    params(Generation),
    responses(wire::VideoStream, wire::VideoStreaming)
)]
async fn video_stream(
    State(s): State<App>,
    q: std::result::Result<Query<Generation>, QueryRejection>,
) -> Result<Response> {
    stream(&s.media, Kind::Video, q).await
}

/// 音声の取得元を列挙する
///
/// 表示名 `name` と接続用識別子 `device` の一覧を返す。`warnings` が空でない場合は、一部の取得方式で列挙に失敗し候補が欠けている可能性がある。
#[utoipa::path(post, path = "/audio/list", tag = "audio", operation_id = "audio_list",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "検出した音声の取得元一覧と列挙時の警告。", body = ref(schema::<media::Devices>()),
        examples(
            ("mock" = (value = json!(samples::video_list_mock())))
        )), wire::Enumerate)
)]
async fn audio_list(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Devices>> {
    s.devices(Kind::Audio).await.map(Json)
}

/// 音声の取得を開始する
///
/// `/audio/list` で得た `device` を指定して取得を開始する。すでに接続済みの場合は先に `/audio/disconnect` を呼ぶ。異常終了後は明示的に再接続する。
#[utoipa::path(post, path = "/audio/connect", tag = "audio", operation_id = "audio_connect",
    request_body(content = ref(schema::<Connect>()),
        examples(
            ("mock" = (value = json!({"device":"mock"})))
        )),
    responses((status = 200, description = "接続後の音声機器の状態。", body = ref(schema::<media::Status<media::Audio>>()),
        examples(
            ("mock" = (value = json!(samples::audio_connect_mock())))
        )), wire::MediaConnect)
)]
async fn audio_connect(
    State(s): State<App>,
    Args(a): Args<Connect>,
) -> Result<Json<media::Status>> {
    s.media_connect(Kind::Audio, a).await.map(Json)
}

/// 音声の取得と配信を停止する
///
/// 音声の取得と連続配信を終了する。同じ Ponkan で映像側が取得中であれば機器の接続を維持する。未接続時や異常時でも成功し、直前の異常状態と `error` を解消する。
/// 成功時は切断処理を行った世代の未接続状態を返すため、並行して再接続された可能性がある場合は `/audio/status` で最新状態を確認する。解放待ちで取得側が失敗した場合は `device_error`、待機期限を超えた場合は `release_timeout` を返す。
#[utoipa::path(post, path = "/audio/disconnect", tag = "audio", operation_id = "audio_disconnect",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "切断後の音声機器の状態。", body = ref(schema::<media::Status<media::Audio>>()),
        examples(
            ("released" = (value = json!(samples::video_disconnect_released())))
        )), wire::Release)
)]
async fn audio_disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Status>> {
    s.media.disconnect(Kind::Audio).await.map(Json)
}

/// 音声の接続状態を確認する
///
/// `status` で `connecting`（接続処理中）・`connected`（接続済み）・`releasing`（解放中）・`failed`（異常）・`disconnected`（未接続）を区別する。取得停止中は `format` が `null` になり、異常の詳細は `error` に残る。
#[utoipa::path(post, path = "/audio/status", tag = "audio", operation_id = "audio_status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在の音声機器の状態。", body = ref(schema::<media::Status<media::Audio>>()),
        examples(
            ("mock" = (value = json!(samples::audio_connect_mock())))
        )))
)]
async fn audio_status(State(s): State<App>, _: Args<Empty>) -> Json<media::Status> {
    Json(s.media.status(Kind::Audio))
}

/// 音声の形式と接続世代を取得する
///
/// 連続配信を開始する前に形式を確認し、`generation` の値を `/audio/stream` のクエリに渡す。
#[utoipa::path(post, path = "/audio/format", tag = "audio", operation_id = "audio_format",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在の音声形式と接続世代。", body = ref(schema::<media::Audio>()),
        examples(
            ("mock" = (value = json!(samples::audio_format_mock())))
        )), wire::DisconnectedError)
)]
async fn audio_format(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::StreamFormat>> {
    s.media.format(Kind::Audio).map(Json)
}

/// 音声の連続配信を受け取る
///
/// PCM をチャンネル交互に送る。`s16le` では全チャンネル 1 サンプル分（1 サンプル組）が `2 × channels` バイトになる。未送信分が保持時間を超えると古いデータから破棄する。本文中にヘッダーや時刻は付かない。
///
/// 本文は一括読み込みせず逐次読み取り、HTTP チャンクをまたいでサンプル組単位に組み立てる。配信終了時は末尾の不完全なデータを捨てる。終了時や `409 format_changed` では `/audio/status` で接続状態を確認し、`/audio/format` で形式と接続世代を再取得する。
#[utoipa::path(
    get,
    path = "/audio/stream",
    tag = "audio",
    operation_id = "audio_stream",
    params(Generation),
    responses(wire::Stream, wire::Streaming)
)]
async fn audio_stream(
    State(s): State<App>,
    q: std::result::Result<Query<Generation>, QueryRejection>,
) -> Result<Response> {
    stream(&s.media, Kind::Audio, q).await
}

async fn stream(
    media: &media::Media,
    kind: Kind,
    q: std::result::Result<Query<Generation>, QueryRejection>,
) -> Result<Response> {
    let Query(q) = q.map_err(invalid)?;
    let (g, content_type, stream) = media
        .stream(
            kind,
            q.generation
                .as_deref()
                .map(ids::generation_number)
                .transpose()?,
        )
        .await?;
    Ok((
        [
            ("content-type", content_type.to_owned()),
            ("x-iota-generation", ids::generation(g)),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct Generation {
    /// `/video/format` または `/audio/format` で得た接続世代を URL エンコードして指定する。省略時は接続時点の世代を使う。
    #[param(min_length = 1)]
    generation: Option<String>,
}
/// 最新の静止画を取得する
///
/// `{}` を送ると最新の静止画を PNG で返す。`after_us` を省略して `wait_us` に 1 以上を指定すると、要求時刻より後に取得した画像を待つ。`after_us` を指定すると、取得時刻がその値を厳密に超える画像を待つ。このとき `wait_us` を省略すると上限 `limits.max_wait_us` まで待つ。いずれの場合も `wait_us: 0` は待たずに即時判定する。
///
/// 入力後の例では `sent_us` の最後の値を `after_us` に渡している。PC 側の送信開始より後に取得した画像でも、ゲーム画面への反映は保証されない。待機時間内に取得できなくても入力は再送せず、観測だけをやり直す。
///
/// 指定した最大寸法内に収まるよう縦横比を保って縮小し、拡大は行わない。`raw` は行末余白のない BGR24 を返す。実際の寸法・取得時刻・接続世代は応答の `X-Iota-*` ヘッダーで確認する。
#[utoipa::path(post, path = "/video/observe", tag = "video", operation_id = "video_observe",
    request_body(content = ref(schema::<FrameRequest>()),
        examples(
            ("after_input" = (value = json!(samples::video_observe_request_after_input()))),
            ("next_png" = (value = json!({"wait_us":1000000,"max_width":640}))),
            ("latest" = (value = json!({})))
        )),
    responses(wire::Snapshot, wire::Observe)
)]
async fn observe(State(s): State<App>, a: FrameRequest) -> Result<Response> {
    let (image, meta) = s.snapshot(a.observe, None).await?.render(a.format).await?;
    Ok((
        [
            ("content-type", image.content_type().to_owned()),
            ("x-iota-generation", meta.generation),
            ("x-iota-width", meta.width.to_string()),
            ("x-iota-height", meta.height.to_string()),
            ("x-iota-at-us", meta.at_us.to_string()),
        ],
        image.into_bytes(),
    )
        .into_response())
}
