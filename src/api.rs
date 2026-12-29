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

/// サーバー時計を読む
///
/// 現在の QPC をマイクロ秒で返す。`start_us`、`at_us`、`sent_us`、`after_us` と同じ PC の単調増加時計を使う。
/// 例の `now_us = 4800000` から 200 ms 後に送る場合は `at_us = 5000000`。過去の予定は速やかに送信されるため、通信と受付の時間を見込む。
#[utoipa::path(post, path = "/clock", tag = "server", operation_id = "clock",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "サーバー時計を読む。", body = ref(schema::<Clock>()),
        examples(
            ("QPC" = (value = json!({"clock":"QPC","now_us":4800000})))
        )))
)]
async fn read_clock(_: Args<Empty>) -> Json<Clock> {
    Json(clock())
}
/// 全機器と設定上限を確認する
///
/// `instance_id` が変わったら、以前の予約 ID・接続世代・形式情報を破棄する。各機器の状態は個別に取得するため、並行操作で途中から変わり得る。
///
/// `limits` で自動解除を含む命令数、予約枠、完了履歴、待機時間の上限を確認する。`mcp` の撮影寸法と `limits.max_captures` は MCP 用。記録障害は `recording_errors` に入る。
#[utoipa::path(post, path = "/status", tag = "server", operation_id = "status",
    request_body(content = ref(schema::<Empty>()), example = json!({})),
    responses((status = 200, description = "全機器と設定上限を確認する。", body = ref(schema::<Status>()),
        examples(
            ("disconnected" = (value = json!(samples::status_disconnected())))
        )))
)]
async fn status(State(s): State<App>, _: Args<Empty>) -> Result<Json<Status>> {
    s.status().await.map(Json)
}
