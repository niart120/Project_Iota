use super::output::{AsyncProgress, Capture, PollSlot, Progress};
use super::*;
use crate::{Code, Result, Server, now, observation};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::task::JoinQueue;

#[cfg(test)]
mod tests;

type Shot = Result<(ContentBlock, observation::Metadata)>;

pub(super) async fn act(
    s: &Server,
    sequence: input::Request,
    dims: Observe,
) -> Result<CallToolResult> {
    if sequence.offsets().len() >= s.c.max_captures {
        return Err(Error::new(
            Code::CaptureLimitExceeded,
            format!("最終画像を含めて撮影は {} 枠までです", s.c.max_captures),
        )
        .at("/capture_offsets_us"));
    }
    let offsets = sequence.offsets().to_vec();
    let (receipt, rx) = s.input.submit(sequence).await?;
    scheduled(s, dims, offsets, receipt, rx).await
}

async fn scheduled(
    s: &Server,
    dims: Observe,
    offsets: Vec<i64>,
    receipt: input::Receipt,
    mut rx: oneshot::Receiver<input::Report>,
) -> Result<CallToolResult> {
    let id = receipt.request_id;
    let mut pending = JoinQueue::with_capacity(offsets.len());
    let mut done = None;
    for &offset in &offsets {
        if done.is_none() {
            // 受付時に加算を検査した最終命令よりも、途中枠はすべて早い。
            done = wait_for_slot(&s.log, &mut rx, receipt.start_us + offset).await?;
        }
        if matches!(&done, Some(v) if v.status != input::Status::Completed) {
            break;
        }
        // 枠順に確保し、取得エラーも含めて着手した枠ごとに 1 件を積む。
        let frame = s.snapshot(dims, Some(id)).await;
        pending.spawn(image(frame));
    }
    let result = match done {
        Some(r) => r,
        None => rx.await.map_err(|e| input::report_error(&s.log, e))?,
    };
    Ok(finish_action(s, result, dims, offsets, pending).await)
}

// None のときだけ、入力の終了を待たずにこの枠の撮影へ進む。
async fn wait_for_slot(
    log: &crate::Log,
    rx: &mut oneshot::Receiver<input::Report>,
    due: i64,
) -> Result<Option<input::Report>> {
    loop {
        let left = due - now();
        if left <= 0 {
            // タイマーと終了通知が同時に届いた場合も、確定済みの取消を先に読む。
            return match rx.try_recv() {
                Ok(report) => Ok(Some(report)),
                Err(oneshot::error::TryRecvError::Empty) => Ok(None),
                Err(e) => Err(input::report_error(log, e)),
            };
        }
        let wait = Duration::from_micros(left.min(60_000_000) as u64);
        if let Ok(result) = tokio::time::timeout(wait, &mut *rx).await {
            return result.map(Some).map_err(|e| input::report_error(log, e));
        }
    }
}

async fn finish_action(
    s: &Server,
    result: input::Report,
    dims: Observe,
    offsets: Vec<i64>,
    mut pending: JoinQueue<Shot>,
) -> CallToolResult {
    let last = image(s.snapshot(dims, Some(result.request_id)).await).await;
    if offsets.is_empty() && result.status == input::Status::Completed && last.is_ok() {
        return with_images(
            CallToolResult::success(vec![]),
            &result,
            [(ActionSlot::Final, last)],
        );
    }
    let mut slots = Vec::with_capacity(offsets.len() + 1);
    for offset in offsets {
        let shot = match pending.join_next().await {
            Some(Ok(shot)) => shot,
            Some(Err(e)) => {
                // 診断が無効なら外部向けの要求 ID も生成しない。
                s.log.error(std::fmt::from_fn(|f| {
                    write!(
                        f,
                        "capture {} +{offset} us: {e}",
                        ids::request(result.request_id)
                    )
                }));
                Err(Error::new(
                    Code::Internal,
                    "画像の変換処理で内部エラーが発生しました",
                ))
            }
            // 入力取消・失敗で未着手になった末尾の枠。
            None => Err(Error::new(
                Code::CaptureSkipped,
                "入力の取消または失敗でこの撮影枠には着手しませんでした",
            )),
        };
        slots.push((ActionSlot::Offset(offset), shot));
    }
    slots.push((ActionSlot::Final, last));
    if result.status == input::Status::Failed {
        s.log.warn(std::fmt::from_fn(|f| {
            write!(
                f,
                "MCP act_and_observe {} failed: {}/{}",
                ids::request(result.request_id),
                result.sent,
                result.total
            )
        }));
    }
    action_reply(&result, slots)
}

pub(super) async fn latest(s: &Server, result: input::Report, dims: Observe) -> CallToolResult {
    let last = image(s.snapshot(dims, Some(result.request_id)).await).await;
    let summary = output::PollResult {
        input: AsyncProgress::from(&result),
        captures: [Capture::new(PollSlot::Latest, last.as_ref().err())],
        notice: notice(&result, last.is_err()),
    };
    let reply = CallToolResult::structured(json!(summary));
    with_images(reply, &result, [(PollSlot::Latest, last)])
}

fn notice(report: &input::Report, missing: bool) -> Option<&'static str> {
    match (report.status, missing) {
        (input::Status::Failed, true) => Some(
            "入力に失敗し、画像にも欠落があります。送信済み件数と機器状態を確認し、操作列を自動再送しないでください。",
        ),
        (input::Status::Failed, false) => Some(
            "入力に失敗しました。送信済み件数と機器状態を確認し、操作列を自動再送しないでください。",
        ),
        (input::Status::Cancelled, true) if report.sent > 0 => Some(
            "入力は途中で取り消され、画像にも欠落があります。解除予約も消えたため status で押下状態を確認し、操作列を自動再送しないでください。",
        ),
        (input::Status::Cancelled, true) => Some(
            "入力は送信前に取り消され、画像にも欠落があります。再操作の前に status を確認してください。",
        ),
        (input::Status::Cancelled, false) if report.sent > 0 => Some(
            "入力は途中で取り消されました。解除予約も消えたため status で押下状態を確認し、操作列を自動再送しないでください。",
        ),
        (input::Status::Cancelled, false) => {
            Some("入力は送信前に取り消されました。再操作の前に status を確認してください。")
        }
        (input::Status::Completed, true) => Some(
            "入力は完了しましたが、画像に欠落があります。再入力せず、status で映像を確認してから observe を使ってください。",
        ),
        (input::Status::Pending, true) => Some(
            "操作は受付済みですが、画像に欠落があります。再送せず同じ request_id で poll してください。",
        ),
        (input::Status::Running, true) => Some(
            "操作は実行中ですが、画像に欠落があります。再送せず同じ request_id で poll してください。",
        ),
        _ => None,
    }
}

fn with_images<S: serde::Serialize>(
    mut reply: CallToolResult,
    result: &input::Report,
    shots: impl IntoIterator<Item = (S, Shot)>,
) -> CallToolResult {
    let mut captures = Vec::new();
    for (slot, shot) in shots {
        if let Ok((image, meta)) = shot {
            if reply.structured_content.is_some() {
                reply
                    .content
                    .push(ContentBlock::text(json!({"capture":slot}).to_string()));
            }
            reply.content.push(image);
            captures.push(json!({"slot":slot,"image":meta}));
        }
    }
    let meta = rmcp::object!({
        "instance_id": ids::instance(),
        "request_id": ids::request(result.request_id),
        "start_us": result.start_us,
        "sent_us": result.sent_us,
        "captures": captures,
    });
    reply.with_meta(Some(meta.into()))
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum ActionSlot {
    Final,
    #[serde(untagged)]
    Offset(i64),
}

fn action_reply(result: &input::Report, slots: Vec<(ActionSlot, Shot)>) -> CallToolResult {
    let summary = output::Summary {
        input: Progress::from(result),
        captures: slots
            .iter()
            .map(|(slot, shot)| Capture::new(*slot, shot.as_ref().err()))
            .collect::<Vec<_>>(),
        notice: notice(result, slots.iter().any(|(_, shot)| shot.is_err())),
    };
    let reply = if result.status == input::Status::Failed {
        CallToolResult::structured_error(json!(summary))
    } else {
        CallToolResult::structured(json!(summary))
    };
    with_images(reply, result, slots)
}

pub(super) async fn image(frame: Result<observation::Observation>) -> Shot {
    let (image, meta) = frame?.render(media::ImageFormat::Png).await?;
    let content_type = image.content_type();
    Ok((
        ContentBlock::image(STANDARD.encode(image.into_bytes()), content_type),
        meta,
    ))
}
