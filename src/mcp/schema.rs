//! MCP の公開引数だけを合成。実行時の検査と位置特定は arguments で行う。

use crate::{
    input,
    operations::{Dimension, Poll, no_null_default},
};
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use std::sync::Arc;
pub fn input<T: schemars::JsonSchema + 'static>() -> Arc<JsonObject> {
    rmcp::handler::server::common::schema_for_input::<T>().expect("MCP input object")
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct Dimensions {
    /// この観測だけの上限ピクセル数。省略した辺は status の mcp の既定値を使い、縦横比を保って縮小する。
    #[schemars(default,with="Dimension",transform=no_null_default)]
    max_width: Option<u32>,
    /// この観測だけの上限ピクセル数。省略した辺は status の mcp の既定値を使い、縦横比を保って縮小する。
    #[schemars(default,with="Dimension",transform=no_null_default)]
    max_height: Option<u32>,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
#[schemars(deny_unknown_fields)]
pub(super) struct Act {
    #[schemars(flatten)]
    sequence: input::Request,
    /// 開始からの経過時間（µs）を重複なく昇順で指定。hold_us の自動解除を含む最後の送信予定より前に限る。最終画像を含め status.limits.max_captures 枚まで。
    #[schemars(default,with="Vec<input::Time>",transform=no_null_default,extend("uniqueItems"=true))]
    capture_offsets_us: Option<Vec<i64>>,
    #[schemars(flatten)]
    dims: Dimensions,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
#[schemars(deny_unknown_fields)]
pub(super) struct PollImage {
    #[schemars(flatten)]
    poll: Poll,
    #[schemars(flatten)]
    dims: Dimensions,
}
