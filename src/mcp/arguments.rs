//! rmcp の Parameters<T> は Option の null と省略を区別せず、型エラーの位置も失う。
//! HTTP と同じ検証を通し、操作を始める前に拒否する。
use super::*;
use rmcp::{handler::server::common::FromContextPart, model::JsonObject};
use serde::de::DeserializeOwned;

type Context<'a> = ToolCallContext<'a, Iota>;

fn invalid_params(e: Error) -> ErrorData {
    let problem = e.problem();
    ErrorData::invalid_params(e.detail, Some(problem))
}

pub(super) struct Args<T>(pub T);

impl<T: DeserializeOwned> FromContextPart<Context<'_>> for Args<T> {
    fn from_context_part(ctx: &mut Context<'_>) -> Result<Self, ErrorData> {
        let object = ctx.arguments.take().unwrap_or_default();
        args(Value::Object(object))
            .map(Self)
            .map_err(invalid_params)
    }
}

pub(super) struct Dispatch(pub input::Request);

impl FromContextPart<Context<'_>> for Dispatch {
    fn from_context_part(ctx: &mut Context<'_>) -> Result<Self, ErrorData> {
        let object = ctx.arguments.take().unwrap_or_default();
        input::Request::parse(
            &Value::Object(object),
            false,
            ctx.service.app.c.max_commands,
        )
        .map(Self)
        .map_err(invalid_params)
    }
}

// poll と act_and_observe が観測引数から受け取るのは寸法だけ。
pub(super) const DIMENSION_KEYS: [&str; 2] = ["max_width", "max_height"];

pub(super) struct WithImage<T> {
    pub request: T,
    pub dims: Observe,
}

impl<T> WithImage<T> {
    fn extract(
        ctx: &mut Context<'_>,
        parse: impl FnOnce(Value) -> crate::Result<T>,
    ) -> crate::Result<Self> {
        let mut object = ctx.arguments.take().unwrap_or_default();
        let mut size = JsonObject::new();
        for key in DIMENSION_KEYS {
            if let Some(value) = object.remove(key) {
                size.insert(key.into(), value);
            }
        }
        let dims = args::<Observe>(Value::Object(size))?.for_mcp(&ctx.service.app.c)?;
        let request = parse(Value::Object(object))?;
        Ok(Self { request, dims })
    }
}

impl FromContextPart<Context<'_>> for WithImage<input::Request> {
    fn from_context_part(ctx: &mut Context<'_>) -> Result<Self, ErrorData> {
        let max = ctx.service.app.c.max_commands;
        Self::extract(ctx, |v| input::Request::parse(&v, true, max)).map_err(invalid_params)
    }
}

impl FromContextPart<Context<'_>> for WithImage<Poll> {
    fn from_context_part(ctx: &mut Context<'_>) -> Result<Self, ErrorData> {
        Self::extract(ctx, args).map_err(invalid_params)
    }
}
