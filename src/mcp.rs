use crate::{App, Error, ids, input, media, operations::*};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::tool::{IntoCallToolResult, ToolCallContext, ToolRouter},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
        ProtocolVersion,
    },
    service::RequestContext,
    tool_handler,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock};

mod arguments;
mod capture;
mod output;
mod schema;
mod tools;

static TOOLS: LazyLock<ToolRouter<Iota>> = LazyLock::new(Iota::tool_router);

#[derive(Clone)]
pub struct Iota {
    app: App,
}

pub fn service(s: App, max_body_bytes: usize) -> StreamableHttpService<Iota, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(max_body_bytes);
    StreamableHttpService::new(
        move || Ok(Iota { app: s.clone() }),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

#[tool_handler(router = TOOLS, name = "iota", instructions = "最初に status で接続先と押下状態を確認します。observe で画面を見て、短い操作には act_and_observe を使います。機器・入力状態・予約は全クライアントで共有され、通信切断後も残ります。応答がなくても操作を自動再送しないでください。")]
impl ServerHandler for Iota {
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        // structuredContent を使う。バッチを要求する旧版は提示しない。
        static VERSIONS: &[ProtocolVersion] = &[
            ProtocolVersion::V_2025_06_18,
            ProtocolVersion::V_2025_11_25,
            ProtocolVersion::V_2026_07_28,
        ];
        std::borrow::Cow::Borrowed(VERSIONS)
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = req.name.clone();
        let ctx = ToolCallContext::new(self, req, context);
        let mut response = match TOOLS.call(ctx).await {
            // 引数抽出の失敗と実行時の失敗を同じツール結果に揃える。
            Err(ErrorData {
                code: ErrorCode::INVALID_PARAMS,
                data: Some(problem),
                ..
            }) if problem_fields(&problem).is_some() => {
                CallToolResult::structured_error(problem).into()
            }
            Err(e) => {
                let message = format_args!("MCP tools/call {name} {}: {}", e.code.0, e.message);
                match e.code {
                    ErrorCode::INTERNAL_ERROR => self.app.log.error(message),
                    _ => self.app.log.warn(message),
                }
                return Err(e);
            }
            Ok(response) => response,
        };

        // rmcp は structured_error に同じ内容のテキストも用意する。
        // Problem は診断後にテキストだけを返す。受理後の入力結果は構造化したまま残す。
        if let CallToolResponse::Complete(result) = &mut response
            && result.is_error == Some(true)
            && let Some((code, detail)) =
                result.structured_content.as_ref().and_then(problem_fields)
        {
            self.app
                .log
                .api_error(format_args!("MCP {name}"), code, detail);
            result.structured_content = None;
        }
        Ok(response)
    }
}

fn problem_fields(value: &Value) -> Option<(&str, &str)> {
    value["type"]
        .as_str()?
        .strip_prefix(crate::error::PROBLEM_PREFIX)?;
    Some((value["code"].as_str()?, value["detail"].as_str()?))
}

impl IntoCallToolResult for Error {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::structured_error(self.problem()).into())
    }
}
