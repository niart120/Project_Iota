use utoipa_axum::{router::OpenApiRouter, routes};
mod extract;
mod input;
mod media;
mod middleware;
mod samples;
pub(crate) mod wire;

use crate::{
    App, Code, Error, Result, mcp,
    operations::{Clock, Empty, Status, clock},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    middleware::map_request_with_state,
};
use extract::Args;
#[cfg(test)]
pub(crate) use extract::FrameRequest;
#[cfg(test)]
pub(crate) use input::InputResponse;

// utoipa の ref は式を受け取れる。生成名は Schemars の型から取得する。
pub(crate) fn schema<T: schemars::JsonSchema>() -> String {
    utoipa::openapi::Ref::from_schema_name(T::schema_name()).ref_location
}

pub(super) const MAX_BODY_BYTES: usize = 4 << 20;

pub fn router(app: App) -> Router {
    let routes = Router::new()
        .nest("/api/v1", http_api().split_for_parts().0)
        .merge(mcp_router(&app))
        .fallback(|| async {
            Error::new(Code::RouteNotFound, "指定した API パスは存在しません")
        })
        .method_not_allowed_fallback(method_error);
    middleware::apply(routes, &app).with_state(app)
}

fn mcp_router(app: &App) -> Router<App> {
    Router::new()
        .route_service("/mcp", mcp::service(app.clone(), MAX_BODY_BYTES))
        .route_layer(map_request_with_state(
            app.closing.clone(),
            middleware::interruptible_mcp_body,
        ))
}

async fn method_error() -> Error {
    Error::new(
        Code::MethodNotAllowed,
        "このパスでは指定した HTTP メソッドは使えません",
    )
}

#[cfg(test)]
pub(crate) fn specification() -> utoipa::openapi::OpenApi {
    http_api().into_openapi()
}

fn http_api() -> OpenApiRouter<App> {
    OpenApiRouter::new()
        .routes(routes!(read_clock))
        .routes(routes!(status))
        .nest("/input", input::router())
        .merge(media::router())
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// サーバー時計を取得する
///
/// この PC の単調増加時計（QPC）の現在値をマイクロ秒で返す。`start_us`・`at_us`・`sent_us`・`after_us` と同じ時計基準を使い、現実の日時とは関係しない。
/// 例の `now_us = 4800000` から 200 ms 後に送る場合は `at_us = 5000000` を指定する。すでに予定時刻を過ぎている命令は送信順に従って速やかに送信されるため、通信と受付にかかる時間を見込んで指定する。
#[utoipa::path(post, path = "/clock", tag = "server", operation_id = "clock",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "現在のサーバー時計（QPC）。", body = ref(schema::<Clock>()),
        examples(
            ("QPC" = (value = json!({"clock":"QPC","now_us":4800000})))
        )))
)]
async fn read_clock(_: Args<Empty>) -> Json<Clock> {
    Json(clock())
}
/// 全系統の状態と設定上限を取得する
///
/// `instance_id` が前回から変わっていた場合、以前の要求 ID・接続世代・形式情報を破棄する。各系統の状態は個別に取得するため、並行操作があると 1 回の応答内でも取得時点がわずかにずれる場合がある。
///
/// `limits` には自動解除を含む命令数・予約枠・完了履歴・待機時間の上限が入る。`mcp` の撮影寸法と `limits.max_captures` は MCP 専用。ログ保存の障害は `recording_errors` に記録される。
#[utoipa::path(post, path = "/status", tag = "server", operation_id = "status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "サーバー全体の状態と設定上限。", body = ref(schema::<Status>()),
        examples(
            ("disconnected" = (value = json!(samples::status_disconnected())))
        )))
)]
async fn status(State(s): State<App>, _: Args<Empty>) -> Result<Json<Status>> {
    s.status().await.map(Json)
}
