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
    /// 取得画像の上限幅（ピクセル）。縦横比を保って縮小し、拡大しない。省略時は status の mcp.default_max_width を使う。
    #[schemars(default,with="Dimension",transform=no_null_default)]
    max_width: Option<u32>,
    /// 取得画像の上限高さ（ピクセル）。縦横比を保って縮小し、拡大しない。省略時は status の mcp.default_max_height を使う。
    #[schemars(default,with="Dimension",transform=no_null_default)]
    max_height: Option<u32>,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
#[schemars(deny_unknown_fields)]
pub(super) struct ObserveImage {
    #[schemars(flatten)]
    dims: Dimensions,
    /// 取得時刻がこの QPC 時刻（マイクロ秒）を厳密に超える画像を待つ。
    #[schemars(with="i64",default,transform=no_null_default,range(min=0,max=i64::MAX))]
    after_us: Option<i64>,
    /// 最大待機時間（マイクロ秒）。上限は limits.max_wait_us。0 は待たずに判定する。after_us を省略して 1 以上を指定すると要求時刻より後の画像を待つ。after_us 指定時に省略すると limits.max_wait_us を使う。
    #[schemars(with="i64",default,transform=no_null_default,range(min=0,max=i64::MAX))]
    wait_us: Option<i64>,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
#[schemars(deny_unknown_fields)]
pub(super) struct Act {
    #[schemars(flatten)]
    sequence: input::Request,
    /// 開始予定時刻からの経過時間（マイクロ秒）を重複なく昇順で指定する。hold_us の自動解除を含む最後の送信予定より前に限る。最終画像を含めて status の limits.max_captures 枠まで。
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
