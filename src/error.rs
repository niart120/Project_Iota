use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    AlreadyConnected,
    Cancelled,
    CaptureLimitExceeded,
    CaptureSkipped,
    CommandLimitExceeded,
    DeviceReleasing,
    MockDisabled,
    RouteNotFound,
    ShuttingDown,
    UnsupportedMediaType,
    DeviceError,
    Disconnected,
    Forbidden,
    FormatChanged,
    Internal,
    InvalidArgument,
    MethodNotAllowed,
    NoFrame,
    RequestNotFound,
    InstanceMismatch,
    QueueFull,
    EnumerationTimeout,
    ReleaseTimeout,
    FrameNotReady,
    PayloadTooLarge,
    UnsupportedInput,
}
impl Code {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::AlreadyConnected => ("already_connected", "機器は接続済みです"),
            Self::CaptureSkipped => ("capture_skipped", "途中撮影を実施しませんでした"),
            Self::CaptureLimitExceeded => ("capture_limit_exceeded", "撮影枠の上限を超えています"),
            Self::CommandLimitExceeded => ("command_limit_exceeded", "命令数の上限を超えています"),
            Self::DeviceReleasing => ("device_releasing", "機器を解放中です"),
            Self::MockDisabled => ("mock_disabled", "模擬機器の利用が無効です"),
            Self::RouteNotFound => ("route_not_found", "API パスが見つかりません"),
            Self::ShuttingDown => ("shutting_down", "サーバーは終了処理中です"),
            Self::Cancelled => ("cancelled", "応答処理が中断されました"),
            Self::UnsupportedMediaType => ("unsupported_media_type", "要求のメディア型が不正です"),
            Self::DeviceError => ("device_error", "機器の処理に失敗しました"),
            Self::Disconnected => ("disconnected", "機器が接続されていません"),
            Self::Forbidden => ("forbidden", "接続元が許可されていません"),
            Self::FormatChanged => ("format_changed", "接続世代が変わりました"),
            Self::Internal => ("internal", "内部エラーが発生しました"),
            Self::InvalidArgument => ("invalid_argument", "引数が不正です"),
            Self::MethodNotAllowed => ("method_not_allowed", "HTTP メソッドが許可されていません"),
            Self::NoFrame => ("no_frame", "画像がまだ届いていません"),
            Self::RequestNotFound => ("request_not_found", "非同期要求が見つかりません"),
            Self::InstanceMismatch => ("instance_mismatch", "IOTA の起動 ID が一致しません"),
            Self::QueueFull => ("queue_full", "入力予約の空きが不足しています"),
            Self::EnumerationTimeout => ("enumeration_timeout", "機器列挙の待機時間を超えました"),
            Self::ReleaseTimeout => ("release_timeout", "機器解放の待機時間を超えました"),
            Self::FrameNotReady => ("frame_not_ready", "観測条件を満たす画像がありません"),
            Self::PayloadTooLarge => ("payload_too_large", "要求本文が大きすぎます"),
            Self::UnsupportedInput => ("unsupported_input", "接続機器が入力に対応していません"),
        }
    }
    pub(crate) fn as_str(self) -> &'static str {
        self.labels().0
    }

    pub(crate) fn status(self) -> StatusCode {
        use Code::*;
        match self {
            Forbidden | MockDisabled => StatusCode::FORBIDDEN,
            RouteNotFound | RequestNotFound => StatusCode::NOT_FOUND,
            MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            FrameNotReady | QueueFull | UnsupportedInput | DeviceReleasing | Cancelled
            | CaptureSkipped => StatusCode::CONFLICT,
            ShuttingDown | EnumerationTimeout | ReleaseTimeout | DeviceError => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Internal => StatusCode::INTERNAL_SERVER_ERROR,
            AlreadyConnected | Disconnected | FormatChanged | NoFrame | InstanceMismatch => {
                StatusCode::CONFLICT
            }
            InvalidArgument | CommandLimitExceeded | CaptureLimitExceeded => {
                StatusCode::BAD_REQUEST
            }
        }
    }
}
impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
#[derive(Debug, Clone)]
pub struct Error {
    pub code: Code,
    pub detail: String,
    pub pointer: Option<String>,
}
pub(crate) const PROBLEM_PREFIX: &str = "urn:iota:";
pub type Result<T> = std::result::Result<T, Error>;
#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct Problem<'a> {
    #[schemars(extend("format"="uri"))]
    r#type: String,
    title: &'a str,
    #[schemars(range(min = 400, max = 599))]
    status: u16,
    /// 問題の種類を表す短い識別子。未知の値も失敗として扱い、操作を自動再送しない。
    #[schemars(length(min = 1))]
    code: &'a str,
    detail: &'a str,
    /// 問題のある項目を示す JSON Pointer。特定できない場合は省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with="String",extend("examples"=["/commands/0/patch/left/0"]))]
    pointer: Option<&'a str>,
}
impl Error {
    pub(crate) fn internal(
        log: &crate::Log,
        detail: &'static str,
        cause: impl std::fmt::Display,
    ) -> Self {
        log.error(format_args!("{detail}: {cause}"));
        Self::new(Code::Internal, detail)
    }

    pub fn shutting_down() -> Self {
        Self::new(Code::ShuttingDown, "サーバーの終了処理を開始しました")
    }

    pub fn new(code: Code, detail: impl ToString) -> Self {
        Self {
            code,
            detail: detail.to_string(),
            pointer: None,
        }
    }
    pub fn at(mut self, pointer: impl Into<String>) -> Self {
        self.pointer = Some(pointer.into());
        self
    }
    pub fn problem(&self) -> Value {
        serde_json::to_value(self.as_problem()).unwrap()
    }
    pub(crate) fn as_problem(&self) -> Problem<'_> {
        let (code, title) = self.code.labels();
        Problem {
            r#type: format!("{PROBLEM_PREFIX}{code}"),
            title,
            status: self.code.status().as_u16(),
            code,
            detail: &self.detail,
            pointer: self.pointer.as_deref(),
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = (
            self.code.status(),
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(self.problem()),
        )
            .into_response();
        response.extensions_mut().insert(self);
        response
    }
}

pub fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

// Serde は位置引数や Option の null も受理する。引数と命令行は名前付きで省略だけを許す。
pub fn object(
    value: &Value,
    path: impl std::fmt::Display,
) -> Result<&serde_json::Map<String, Value>> {
    let fields = value.as_object().ok_or_else(|| {
        Error::new(Code::InvalidArgument, "オブジェクトで指定してください").at(path.to_string())
    })?;
    if let Some((key, _)) = fields.iter().find(|(_, v)| v.is_null()) {
        return Err(Error::new(
            Code::InvalidArgument,
            "null は使用できません。値のない項目は省略してください",
        )
        .at(format!("{path}/{}", escape(key))));
    }
    Ok(fields)
}

pub fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    use serde_path_to_error::Segment;
    serde_path_to_error::deserialize(value).map_err(|e| {
        let mut pointer = String::new();
        for part in e.path() {
            let key = match part {
                Segment::Seq { index } => index.to_string(),
                Segment::Map { key } => key.clone(),
                Segment::Enum { variant } => variant.clone(),
                Segment::Unknown => break,
            };
            pointer.push('/');
            pointer.push_str(&escape(&key));
        }
        Error::new(Code::InvalidArgument, e.inner()).at(pointer)
    })
}
