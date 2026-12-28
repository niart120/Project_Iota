use super::{
    extract::{Args, FrameRequest},
    method_error,
};
use super::{samples, schema, wire};
use crate::{
    App, Result, ids, media,
    operations::{Connect, Empty, invalid},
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
/// 機器名と接続用の device を返す。warnings があれば候補が一部欠けている場合がある。
#[utoipa::path(post, path = "/video/list", tag = "video", operation_id = "video_list",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "映像の取得元を列挙する。", body = ref(schema::<media::Devices>()),
        examples(
            ("mock" = (value = json!(samples::video_list_mock())))
        )), wire::Enumerate)
)]
async fn video_list(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Devices>> {
    s.devices(Kind::Video).await.map(Json)
}

/// 映像の取得を開始する
///
/// list の device で指定する。接続中の切り替えには先に disconnect を呼ぶ。異常終了後の接続は明示的にやり直す。
#[utoipa::path(post, path = "/video/connect", tag = "video", operation_id = "video_connect",
    request_body(content = ref(schema::<Connect>()),
        examples(
            ("mock" = (value = json!({"device":"mock"})))
        )),
    responses((status = 200, description = "映像の取得を開始する。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("mock" = (value = json!(samples::video_connect_mock())))
        )), wire::MediaConnect)
)]
async fn video_connect(
    State(s): State<App>,
    Args(a): Args<Connect>,
) -> Result<Json<media::Status>> {
    s.media_connect(Kind::Video, a).await.map(Json)
}

/// 映像の取得と配信を停止する
///
/// 指定系統のストリームを終了する。同じ Ponkan の別系統が取得中なら機器の接続を維持する。
/// 成功時は対象世代の切断結果を返す。解放待ちで取得側が失敗を報告した場合は device_error、期限を超えた場合は release_timeout。最新の接続状態は status で確認する。
#[utoipa::path(post, path = "/video/disconnect", tag = "video", operation_id = "video_disconnect",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "映像の取得と配信を停止する。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("released" = (value = json!(samples::video_disconnect_released())))
        )), wire::Release)
)]
async fn video_disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Status>> {
    s.media.disconnect(Kind::Video).await.map(Json)
}

/// 映像の接続状態を確認する
///
/// status で接続中・利用可能・解放中・異常・未接続を区別する。取得停止中は format が null になり、異常の詳細は error に残る。
#[utoipa::path(post, path = "/video/status", tag = "video", operation_id = "video_status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "映像の接続状態を確認する。", body = ref(schema::<media::Status<media::Video>>()),
        examples(
            ("mock" = (value = json!(samples::video_connect_mock())))
        )))
)]
async fn video_status(State(s): State<App>, _: Args<Empty>) -> Json<media::Status> {
    Json(s.media.status(Kind::Video))
}

/// 映像の形式と接続世代を取得する
///
/// 配信開始前に形式を確認し、generation の値を video/stream のクエリーに渡す。
#[utoipa::path(post, path = "/video/format", tag = "video", operation_id = "video_format",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "映像の形式と接続世代を取得する。", body = ref(schema::<media::Video>()),
        examples(
            ("mock" = (value = json!(samples::video_format_mock())))
        )), wire::DisconnectedError)
)]
async fn video_format(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::StreamFormat>> {
    s.media.format(Kind::Video).map(Json)
}

/// 映像の連続配信を受け取る
///
/// 左上から行順に BGR24 を送る。1 枚は `width × height × 3` バイト。送信中の画像が完了したら、最新の未送信画像を選ぶ。本文中にヘッダーや時刻は付かない。
///
/// 本文は逐次読み取り、HTTP チャンクをまたいで組み立てる。配信終了時は末尾の不完全なデータを捨てる。終了時や `409 format_changed` では接続状態を確認し、`/video/format` で形式と世代を再取得する。
#[utoipa::path(
    get,
    path = "/video/stream",
    tag = "video",
    operation_id = "video_stream",
    params(Generation),
    responses(wire::Stream, wire::Streaming)
)]
async fn video_stream(
    State(s): State<App>,
    q: std::result::Result<Query<Generation>, QueryRejection>,
) -> Result<Response> {
    stream(&s.media, Kind::Video, q)
}

/// 音声の取得元を列挙する
///
/// 機器名と接続用の device を返す。warnings があれば候補が一部欠けている場合がある。
#[utoipa::path(post, path = "/audio/list", tag = "audio", operation_id = "audio_list",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "音声の取得元を列挙する。", body = ref(schema::<media::Devices>()),
        examples(
            ("mock" = (value = json!(samples::video_list_mock())))
        )), wire::Enumerate)
)]
async fn audio_list(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Devices>> {
    s.devices(Kind::Audio).await.map(Json)
}

/// 音声の取得を開始する
///
/// list の device で指定する。接続中の切り替えには先に disconnect を呼ぶ。異常終了後の接続は明示的にやり直す。
#[utoipa::path(post, path = "/audio/connect", tag = "audio", operation_id = "audio_connect",
    request_body(content = ref(schema::<Connect>()),
        examples(
            ("mock" = (value = json!({"device":"mock"})))
        )),
    responses((status = 200, description = "音声の取得を開始する。", body = ref(schema::<media::Status<media::Audio>>()),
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
/// 指定系統のストリームを終了する。同じ Ponkan の別系統が取得中なら機器の接続を維持する。
/// 成功時は対象世代の切断結果を返す。解放待ちで取得側が失敗を報告した場合は device_error、期限を超えた場合は release_timeout。最新の接続状態は status で確認する。
#[utoipa::path(post, path = "/audio/disconnect", tag = "audio", operation_id = "audio_disconnect",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "音声の取得と配信を停止する。", body = ref(schema::<media::Status<media::Audio>>()),
        examples(
            ("released" = (value = json!(samples::video_disconnect_released())))
        )), wire::Release)
)]
async fn audio_disconnect(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::Status>> {
    s.media.disconnect(Kind::Audio).await.map(Json)
}

/// 音声の接続状態を確認する
///
/// status で接続中・利用可能・解放中・異常・未接続を区別する。取得停止中は format が null になり、異常の詳細は error に残る。
#[utoipa::path(post, path = "/audio/status", tag = "audio", operation_id = "audio_status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "音声の接続状態を確認する。", body = ref(schema::<media::Status<media::Audio>>()),
        examples(
            ("mock" = (value = json!(samples::audio_connect_mock())))
        )))
)]
async fn audio_status(State(s): State<App>, _: Args<Empty>) -> Json<media::Status> {
    Json(s.media.status(Kind::Audio))
}

/// 音声の形式と接続世代を取得する
///
/// 配信開始前に形式を確認し、generation の値を audio/stream のクエリーに渡す。
#[utoipa::path(post, path = "/audio/format", tag = "audio", operation_id = "audio_format",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "音声の形式と接続世代を取得する。", body = ref(schema::<media::Audio>()),
        examples(
            ("mock" = (value = json!(samples::audio_format_mock())))
        )), wire::DisconnectedError)
)]
async fn audio_format(State(s): State<App>, _: Args<Empty>) -> Result<Json<media::StreamFormat>> {
    s.media.format(Kind::Audio).map(Json)
}

/// 音声の連続配信を受け取る
///
/// PCM をチャンネル交互に送る。`s16le` では 1 サンプル組が `2 × channels` バイト。未送信分が保持時間を超えると古いデータを破棄する。本文中にヘッダーや時刻は付かない。
///
/// 本文は逐次読み取り、HTTP チャンクをまたいで組み立てる。配信終了時は末尾の不完全なデータを捨てる。終了時や `409 format_changed` では接続状態を確認し、`/audio/format` で形式と世代を再取得する。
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
    stream(&s.media, Kind::Audio, q)
}

fn stream(
    media: &media::Media,
    kind: Kind,
    q: std::result::Result<Query<Generation>, QueryRejection>,
) -> Result<Response> {
    let Query(q) = q.map_err(invalid)?;
    let (g, stream) = media.stream(
        kind,
        q.generation
            .as_deref()
            .map(ids::generation_number)
            .transpose()?,
    )?;
    Ok((
        [
            ("content-type", "application/octet-stream".to_owned()),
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
    /// format で得た値を URL エンコードして指定する。省略時は接続時点の世代。
    #[param(min_length = 1)]
    generation: Option<String>,
}
/// 最新の静止画を取得する
///
/// `{}` で最新の PNG を取得する。`wait_us` だけを正値にすると要求時刻より後の画像を待つ。`after_us` を指定すると、その値を厳密に超える取得時刻の画像を待つ。この場合の待機時間は省略時 `limits.max_wait_us`。いずれも `wait_us: 0` なら即時判定する。
///
/// 入力後の例では `sent_us` の最後の値を `after_us` に渡す。PC 側の送信開始より後に取得した画像でも、ゲームへの反映は保証されない。待機切れなら入力を再送せず、観測をやり直す。
///
/// 指定寸法内に縦横比を保って縮小する。`raw` は行末の余白がない BGR24。実寸・取得時刻・接続世代は応答の `X-Iota-*` ヘッダーで確認する。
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
