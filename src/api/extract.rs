use crate::{
    App, Code, Error, Result, input,
    media::ImageFormat,
    operations::{Observe, args, invalid, string_enum},
};
use axum::{
    Json,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::{StatusCode, header},
};
use serde::de::DeserializeOwned;
use serde_json::Value;

fn rejected(error: JsonRejection) -> Error {
    match error.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Error::new(Code::PayloadTooLarge, error),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => Error::new(Code::UnsupportedMediaType, error),
        _ => invalid(error.body_text()),
    }
}

async fn json_body(req: Request, app: &App) -> Result<Value> {
    if req.uri().query().is_some() {
        return Err(invalid("このパスではクエリ文字列を指定できません"));
    }
    // Json は application/*+json も許す。IOTA の POST は application/json に限定する。
    let mime = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if !mime.is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json")) {
        return Err(Error::new(
            Code::UnsupportedMediaType,
            "Content-Type に application/json を指定してください",
        ));
    }

    tokio::select! {
        biased;
        _ = app.closing.cancelled() => Err(Error::shutting_down()),
        result = Json::<Value>::from_request(req, app) => result.map(|Json(value)| value).map_err(rejected),
    }
}

pub(super) struct Args<T>(pub T);

impl<T: DeserializeOwned> FromRequest<App> for Args<T> {
    type Rejection = Error;

    async fn from_request(req: Request, app: &App) -> Result<Self> {
        args(json_body(req, app).await?).map(Self)
    }
}

pub(crate) struct Sequence(pub(super) input::Request);
impl FromRequest<App> for Sequence {
    type Rejection = Error;

    async fn from_request(req: Request, app: &App) -> Result<Self> {
        input::Request::parse(&json_body(req, app).await?, false, app.c.max_commands).map(Self)
    }
}

#[derive(schemars::JsonSchema)]
#[schemars(rename = "Observe", deny_unknown_fields)]
pub(crate) struct FrameRequest {
    #[schemars(default)]
    pub(super) format: ImageFormat,
    #[schemars(flatten)]
    pub(super) observe: Observe,
}

impl FromRequest<App> for FrameRequest {
    type Rejection = Error;

    async fn from_request(req: Request, app: &App) -> Result<Self> {
        // serde(flatten) で復号すると Observe 内の型エラーで JSON Pointer が失われる。
        let mut body = json_body(req, app).await?;
        let format = match body.as_object_mut().and_then(|obj| obj.remove("format")) {
            Some(value) => string_enum(value).map_err(|e| invalid(e).at("/format"))?,
            None => ImageFormat::default(),
        };
        Ok(Self {
            format,
            observe: args::<Observe>(body)?.checked()?,
        })
    }
}
