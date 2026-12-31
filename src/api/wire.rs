//! HTTP 固有の成功応答と、各操作で起こり得る失敗の組み合わせ。
use crate::Code::{self, *};
use std::collections::BTreeMap;
use utoipa::{
    IntoResponses,
    openapi::{Content, Ref, RefOr, Response, ResponseBuilder},
};

pub(crate) const BINARY: &str = "Binary";

type Responses = BTreeMap<String, RefOr<Response>>;

pub(super) struct Snapshot;
impl IntoResponses for Snapshot {
    fn responses() -> Responses {
        let binary = Content::new(Some(Ref::from_schema_name(BINARY)));
        let mut response = ResponseBuilder::new()
            .description("最新の静止画データ（PNG または BGR24）。")
            .content("image/png", binary.clone())
            .content("application/octet-stream", binary);
        for name in ["Width", "Height", "At-Us", "Generation"] {
            response = response.header_ref(
                format!("X-Iota-{name}"),
                Ref::new(format!("#/components/headers/{name}")),
            );
        }
        [("200".into(), response.build().into())].into()
    }
}
pub(super) struct Stream;
impl IntoResponses for Stream {
    fn responses() -> Responses {
        stream("application/octet-stream", "PCM 音声の連続配信。")
    }
}
pub(super) struct VideoStream;
impl IntoResponses for VideoStream {
    fn responses() -> Responses {
        stream(
            "video/mp4",
            "H.264 または H.265 映像の連続配信（fragmented MP4）。",
        )
    }
}
fn stream(content_type: &str, description: &str) -> Responses {
    let response = ResponseBuilder::new()
        .description(description)
        .content(
            content_type,
            Content::new(Some(Ref::from_schema_name(BINARY))),
        )
        .header_ref(
            "X-Iota-Generation",
            Ref::new("#/components/headers/Generation"),
        )
        .build();
    [("200".into(), response.into())].into()
}

fn detail(code: Code) -> &'static str {
    match code {
        InvalidArgument => "本文・引数・値の組み合わせが不正です。",
        InstanceMismatch => {
            "指定された起動 ID と一致しません。条件を外したり起動 ID を差し替えたりして自動再送しないでください。"
        }
        UnsupportedInput => {
            "接続機器の対応機能を status の input.capabilities で確認してください。"
        }
        MockDisabled => "起動設定でこの系統の mock が許可されていません。",
        CommandLimitExceeded => {
            "展開後の命令数が要求上限または予約枠の上限を超えています。操作列を短くしてください。"
        }
        DeviceReleasing => "前の取得元を解放中です。状態を確認してください。",
        ShuttingDown => "サーバーの終了処理を開始したため、要求を受け付けられません。",
        Forbidden => "Host または Origin を確認してください。",
        RequestNotFound => {
            "未登録、保持件数の範囲外、同期実行で完了済み、または以前の起動の要求 ID です。"
        }
        MethodNotAllowed => "HTTP メソッドが異なります。",
        Disconnected => "機器が未接続、または処理中に切断されました。",
        AlreadyConnected => "別の接続を開始するには先に切断してください。",
        FormatChanged => "異なる接続世代です。形式を取得し直してください。",
        NoFrame => "接続後、まだ画像が届いていません。",
        FrameNotReady => "指定時刻より後の画像を待機時間内に取得できませんでした。",
        PayloadTooLarge => "要求本文の上限は 4 MiB です。",
        UnsupportedMediaType => "Content-Type に application/json を指定してください。",
        QueueFull => "展開後の命令が予約の空き枠に収まりません。",
        Internal => "内部処理に失敗しました。",
        DeviceError => "機器の状態と診断ログを確認してください。",
        EnumerationTimeout => "機器列挙の待機時間が上限を超えました。",
        ReleaseTimeout => "機器解放の待機時間が上限を超えました。",
        Cancelled | CaptureLimitExceeded | CaptureSkipped | RouteNotFound => {
            unreachable!("not an HTTP operation response")
        }
    }
}

pub(crate) const COMMON: &[Code] = &[
    InvalidArgument,
    Forbidden,
    MethodNotAllowed,
    Internal,
    ShuttingDown,
];

// 操作側には固有の失敗だけを列挙する。同じ HTTP ステータスの共通エラーも許す。
fn problems(codes: &[Code]) -> Responses {
    let mut groups = BTreeMap::<u16, Vec<Code>>::new();
    for &code in codes {
        groups.entry(code.status().as_u16()).or_default().push(code);
    }
    for &common in COMMON {
        if let Some(group) = groups.get_mut(&common.status().as_u16()) {
            group.insert(0, common);
        }
    }
    groups
        .into_iter()
        .map(|(status, group)| (status.to_string(), problem(&group).into()))
        .collect()
}

pub(crate) fn problem(group: &[Code]) -> Response {
    use utoipa::openapi::{ContentBuilder, example::ExampleBuilder};
    let examples = group.iter().map(|&code| {
        let mut error = crate::Error::new(code, detail(code));
        if code == InstanceMismatch {
            error = error.at("/instance_id");
        }
        let value = error.problem();
        (
            code.to_string(),
            ExampleBuilder::new().value(Some(value)).build(),
        )
    });
    let content = ContentBuilder::new()
        .schema(Some(Ref::new(super::schema::<crate::error::Problem>())))
        .examples_from_iter(examples)
        .build();
    let descriptions: Vec<_> = group
        .iter()
        .map(|&code| format!("`{code}` {}", detail(code)))
        .collect();
    ResponseBuilder::new()
        .description(descriptions.join("\n\n"))
        .content("application/problem+json", content)
        .build()
}
pub(super) struct Submit;
impl IntoResponses for Submit {
    fn responses() -> Responses {
        problems(&[
            CommandLimitExceeded,
            InstanceMismatch,
            UnsupportedInput,
            Disconnected,
            QueueFull,
        ])
    }
}
pub(super) struct InputConnect;
impl IntoResponses for InputConnect {
    fn responses() -> Responses {
        problems(&[MockDisabled, AlreadyConnected, DeviceError])
    }
}
pub(super) struct InputDisconnect;
impl IntoResponses for InputDisconnect {
    fn responses() -> Responses {
        problems(&[DeviceError])
    }
}
pub(super) struct Stop;
impl IntoResponses for Stop {
    fn responses() -> Responses {
        problems(&[DeviceError, InstanceMismatch])
    }
}
pub(super) struct CancelAll;
impl IntoResponses for CancelAll {
    fn responses() -> Responses {
        problems(&[InstanceMismatch])
    }
}
pub(super) struct Lookup;
impl IntoResponses for Lookup {
    fn responses() -> Responses {
        problems(&[RequestNotFound, InstanceMismatch])
    }
}
pub(super) struct DisconnectedError;
impl IntoResponses for DisconnectedError {
    fn responses() -> Responses {
        problems(&[Disconnected])
    }
}
pub(super) struct MediaConnect;
impl IntoResponses for MediaConnect {
    fn responses() -> Responses {
        problems(&[
            MockDisabled,
            AlreadyConnected,
            Disconnected,
            DeviceReleasing,
            DeviceError,
        ])
    }
}
pub(super) struct Modes;
impl IntoResponses for Modes {
    fn responses() -> Responses {
        problems(&[
            EnumerationTimeout,
            DeviceError,
            AlreadyConnected,
            DeviceReleasing,
        ])
    }
}
pub(super) struct Enumerate;
impl IntoResponses for Enumerate {
    fn responses() -> Responses {
        problems(&[EnumerationTimeout, DeviceError])
    }
}
pub(super) struct VideoStreaming;
impl IntoResponses for VideoStreaming {
    fn responses() -> Responses {
        problems(&[Disconnected, FormatChanged, DeviceError])
    }
}
pub(super) struct Streaming;
impl IntoResponses for Streaming {
    fn responses() -> Responses {
        problems(&[Disconnected, FormatChanged])
    }
}
pub(super) struct Release;
impl IntoResponses for Release {
    fn responses() -> Responses {
        problems(&[ReleaseTimeout, DeviceError])
    }
}
pub(super) struct Observe;
impl IntoResponses for Observe {
    fn responses() -> Responses {
        problems(&[Disconnected, NoFrame, FrameNotReady])
    }
}
