//! MCP 固有の応答型。送信時刻や画像の情報は構造化結果から分離する。
use crate::{Error, error::Problem, ids, input, media, operations::Ports};
use schemars::JsonSchema;
use serde::Serialize;

// 2025 年版の MCP でも出力スキーマを公開するため、oneOf のルートに型を明示する。
#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[schemars(extend("type" = "object"))]
pub(super) enum Candidates {
    Input(Ports),
    Video(media::Devices),
    Audio(media::Devices),
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[schemars(extend("type" = "object"))]
pub(super) enum DeviceStatus {
    Input(input::InputStatus),
    Video(#[schemars(with = "media::Status<media::Video>")] media::Status),
    Audio(#[schemars(with = "media::Status<media::Audio>")] media::Status),
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Progress<'a> {
    status: input::Status,
    #[schemars(range(min = 1))]
    total: usize,
    sent: usize,
    reason: Option<&'a input::Reason>,
}

impl<'a> From<&'a input::Report> for Progress<'a> {
    fn from(report: &'a input::Report) -> Self {
        Self {
            status: report.status,
            total: report.total,
            sent: report.sent,
            reason: report.reason.as_ref(),
        }
    }
}

// 再照会できる非同期の結果だけに ID を含める。
#[derive(Serialize, JsonSchema)]
pub(super) struct AsyncProgress<'a> {
    #[schemars(length(min = 1))]
    request_id: String,
    #[serde(flatten)]
    progress: Progress<'a>,
}

impl<'a> From<&'a input::Report> for AsyncProgress<'a> {
    fn from(report: &'a input::Report) -> Self {
        Self {
            request_id: ids::request(report.request_id),
            progress: report.into(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(super) enum PollSlot {
    Latest,
}

// ok が true か、error が存在するかの一方だけが成立する。
#[derive(Serialize, JsonSchema)]
#[schemars(extend("oneOf" = [{"properties":{"ok":{"const":true}}},{"required":["error"]}]))]
pub(super) struct Capture<'a, S> {
    slot: S,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Problem<'a>")]
    error: Option<Problem<'a>>,
}

impl<'a, S> Capture<'a, S> {
    pub fn new(slot: S, error: Option<&'a Error>) -> Self {
        Self {
            slot,
            ok: error.is_none(),
            error: error.map(Error::as_problem),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Summary<P, C> {
    pub input: P,
    pub captures: C,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub notice: Option<&'static str>,
}

pub(super) type PollResult<'a> = Summary<AsyncProgress<'a>, [Capture<'a, PollSlot>; 1]>;
