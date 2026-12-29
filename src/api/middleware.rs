use crate::{App, Code, Error, Log, Result, Server, now};
use axum::{
    Router,
    body::Body,
    extract::{OriginalUri, Request, State},
    http::{HeaderValue, header},
    middleware::{Next, from_fn_with_state, map_request_with_state},
    response::Response,
};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tower::ServiceBuilder;

pub(super) fn apply(routes: Router<App>, app: &Server) -> Router<App> {
    let admission = Admission::new(app.c.port, app.closing.clone());
    // 拒否した要求も記録し、キャッシュを禁止する。
    routes.layer(
        ServiceBuilder::new()
            .layer(from_fn_with_state(app.log.clone(), access_log))
            .map_response(no_store)
            .layer(map_request_with_state(Arc::new(admission), admit)),
    )
}

async fn access_log(
    State(log): State<Arc<Log>>,
    OriginalUri(uri): OriginalUri,
    req: Request,
    next: Next,
) -> Response {
    let start = now();
    let method = req.method().clone();
    let response = next.run(req).await;
    let path = uri.path();
    let status = response.status();
    // rmcp などの応答には IOTA の Error がない。本文は配信を含むため読まない。
    match response.extensions().get::<Error>() {
        Some(e) => log.api_error(format_args!("{method} {path}"), e.code.as_str(), &e.detail),
        None if status.is_client_error() => log.warn(format_args!("{method} {path} {status}")),
        None if status.is_server_error() => log.error(format_args!("{method} {path} {status}")),
        None => {}
    }
    log.access(start, path, status.as_u16());
    response
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

struct Admission {
    closing: CancellationToken,
    hosts: Vec<String>,
    origins: Vec<String>,
}

impl Admission {
    fn new(port: u16, closing: CancellationToken) -> Self {
        let mut hosts = vec![format!("localhost:{port}"), format!("127.0.0.1:{port}")];
        if port == 80 {
            hosts.extend(["localhost".into(), "127.0.0.1".into()]);
        }
        let origins = hosts.iter().map(|host| format!("http://{host}")).collect();
        Self {
            closing,
            hosts,
            origins,
        }
    }
}

async fn admit(State(policy): State<Arc<Admission>>, req: Request) -> Result<Request> {
    if policy.closing.is_cancelled() {
        return Err(Error::shutting_down());
    }
    for (name, allowed) in [("host", &policy.hosts), ("origin", &policy.origins)] {
        let mut values = req.headers().get_all(name).iter();
        match values.next() {
            None if name == "origin" => continue,
            Some(value)
                if values.next().is_none()
                    && allowed
                        .iter()
                        .any(|v| value.as_bytes().eq_ignore_ascii_case(v.as_bytes())) =>
            {
                continue;
            }
            _ => {
                let detail = if name == "host" {
                    "Host ヘッダーが許可された待受先と一致しません"
                } else {
                    "Origin ヘッダーが許可されたローカル HTTP オリジンではありません"
                };
                return Err(Error::new(Code::Forbidden, detail));
            }
        }
    }
    Ok(req)
}

// rmcp が本文を読んでいる間だけ停止を監視する。受信途中の JSON を
// 正常な EOF として渡したり、受付済みのツール処理を中断したりしない。
pub(super) async fn interruptible_mcp_body(
    State(closed): State<CancellationToken>,
    req: Request,
) -> Request {
    req.map(|body| {
        let mut data = body.into_data_stream();
        Body::from_stream(async_stream::stream! {
            while let Some(chunk) = tokio::select! {
                biased;
                _ = closed.cancelled() => Some(Err(axum::Error::new("shutting down"))),
                chunk = data.next() => chunk,
            } {
                let failed = chunk.is_err();
                yield chunk;
                if failed { break; }
            }
        })
    })
}
