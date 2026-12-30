//! 入力機器・予約・結果の単一所有者。要求を待つタスクは機器をロックしない。
mod command;
mod device;
#[cfg(test)]
mod tests;
#[cfg_attr(target_os = "linux", path = "input/wait_linux.rs")]
mod wait;
mod worker;
pub use worker::{Input, InputWorker};

use crate::log::ExecutionSource;
use crate::{Error, Log, Result, now};
use command::Command;
#[cfg(test)]
use command::Dpad;
pub use command::Request;
pub(crate) use command::State;
pub(crate) use command::Time;

use device::Device;
#[cfg(test)]
use device::Protocol;
pub(crate) use device::Target;
use serde::Serialize;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

fn invalid(detail: impl ToString) -> Error {
    Error::new(crate::Code::InvalidArgument, detail)
}
pub(crate) fn report_error(log: &Log, cause: impl std::fmt::Display) -> Error {
    Error::internal(log, "入力の実行結果を取得できませんでした", cause)
}
fn closed() -> Error {
    Error::new(crate::Code::Internal, "入力処理が終了しています")
}
fn missing() -> Error {
    Error::new(
        crate::Code::RequestNotFound,
        "指定された request_id の結果は保持されていません",
    )
}
fn disconnected() -> Error {
    Error::new(crate::Code::Disconnected, "入力機器が未接続です")
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct Port {
    #[schemars(with = "crate::operations::PortName")]
    pub port: String,
    pub name: Option<String>,
    #[schemars(regex(pattern = "^[0-9A-F]{4}$"))]
    pub vid: Option<String>,
    #[schemars(regex(pattern = "^[0-9A-F]{4}$"))]
    pub pid: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct Capabilities {
    pub buttons: Vec<&'static str>,
    pub dpad: bool,
    pub sticks: [&'static str; 2],
    pub touch: Option<TouchSize>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct TouchSize {
    #[schemars(range(min = 1))]
    pub width: u16,
    #[schemars(range(min = 1))]
    pub height: u16,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Receipt {
    #[serde(serialize_with = "crate::ids::serialize")]
    #[schemars(with = "String", length(min = 1))]
    /// 操作ごとに発行される不透明な文字列。照会と個別取消に使えるのは dispatch で受け付けた要求だけ。
    pub request_id: u64,
    #[schemars(range(min=0,max=i64::MAX))]
    /// 操作列の開始予定時刻（サーバー時計、マイクロ秒）。
    pub start_us: i64,
}

#[derive(Serialize, schemars::JsonSchema, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum InputConnection {
    Disconnected,
    Connected,
    Failed,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct InputStatus {
    status: InputConnection,
    capabilities: Option<Capabilities>,
    /// 現在適用されている接続設定。同じ接続先へ再接続するときの引数として再利用できる。
    target: Option<device::InputTarget>,
    state: Option<State>,
    error: Option<String>,
    /// 全要求の未送信の基本命令数。
    pending_commands: usize,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct Cancelled {
    /// 取り消した要求数。
    pub cancelled: usize,
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "InputProgress")]
pub enum Status {
    Pending,
    Running,
    Completed,
    Cancelled,
    Failed,
}
impl Status {
    fn finished(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(crate) enum ReasonCode {
    Cancel,
    CancelAll,
    Stop,
    Disconnect,
    Shutdown,
    WriteFailed,
    DeviceLost,
}

// 接続・障害復帰の全解除は実行記録だけに残し、操作の終了理由には含めない。
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NeutralReason {
    Connect,
    Recovery,
    #[serde(untagged)]
    End(ReasonCode),
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq, schemars::JsonSchema)]
pub struct Reason {
    /// 終了理由コード。未知の値でも status と sent から実行結果を判断する。
    #[schemars(with = "String", length(min = 1))]
    pub code: ReasonCode,
    pub detail: String,
}
impl Reason {
    fn new(code: ReasonCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq, schemars::JsonSchema)]
#[schemars(rename = "Result")]
pub struct Report {
    #[serde(serialize_with = "crate::ids::serialize")]
    #[schemars(with = "String", length(min = 1))]
    /// 操作ごとに発行される不透明な文字列。照会と個別取消に使えるのは dispatch で受け付けた要求だけ。
    pub request_id: u64,
    /// 受付時に確定した操作列の開始予定時刻（サーバー時計、マイクロ秒）。最初の実送信時刻とは区別する。
    #[schemars(range(min=0,max=i64::MAX))]
    pub start_us: i64,
    pub status: Status,
    #[schemars(range(min = 1))]
    /// 自動解除を含めた展開後の基本命令数。
    pub total: usize,
    /// 送信に成功した基本命令数。
    pub sent: usize,
    /// 送信に成功した各命令の PC 側送信開始時刻（サーバー時計、マイクロ秒）を送信順に並べた配列。ゲーム機側の反映時刻は含まない。
    #[schemars(inner(range(min=0,max=i64::MAX)))]
    pub sent_us: Vec<i64>,
    pub reason: Option<Reason>,
}
struct Job {
    report: watch::Sender<Report>,
    sync: Option<oneshot::Sender<Report>>,
}

struct Scheduler {
    max_pending: usize,
    history: usize,
    log: Arc<Log>,
    device: Option<Device>,
    error: Option<String>,
    state: State,
    next: u64,
    // 同時刻の順序は受付連番、次に要求内の展開順。
    queue: BTreeMap<(i64, u64, usize), Command>,
    live: BTreeMap<u64, Job>,
    saved: BTreeMap<u64, watch::Receiver<Report>>,
    completion_order: VecDeque<u64>,
}

impl Scheduler {
    fn new(max_pending: usize, history: usize, log: Arc<Log>) -> Self {
        Self {
            max_pending,
            history,
            log,
            device: None,
            error: None,
            state: State::default(),
            next: 1,
            queue: BTreeMap::new(),
            live: BTreeMap::new(),
            saved: BTreeMap::new(),
            completion_order: VecDeque::new(),
        }
    }
    fn next_due(&self) -> Option<i64> {
        self.queue.first_key_value().map(|(&(time, _, _), _)| time)
    }

    fn status(&self) -> InputStatus {
        InputStatus {
            status: match (&self.device, &self.error) {
                (Some(_), _) => InputConnection::Connected,
                (None, Some(_)) => InputConnection::Failed,
                _ => InputConnection::Disconnected,
            },
            capabilities: self.device.as_ref().map(|d| d.protocol.capabilities()),
            target: self.device.as_ref().map(|d| d.target.clone()),
            state: self.device.as_ref().map(|_| self.state.clone()),
            error: self.error.clone(),
            pending_commands: self.queue.len(),
        }
    }
    fn connect(&mut self, target: &Target) -> Result<InputStatus> {
        if self.device.is_some() {
            return Err(Error::new(
                crate::Code::AlreadyConnected,
                "先に入力機器を切断してください",
            ));
        }
        self.device = Some(Device::open(target).inspect_err(|e| {
            self.error = Some(e.detail.clone());
            self.log.error(format_args!("input: {}", e.detail));
        })?);
        self.error = None;
        self.neutral_or_disconnect(NeutralReason::Connect)?;
        self.log.info(format_args!("input connected: {target}"));
        Ok(self.status())
    }
    fn disconnect(&mut self) -> Result<InputStatus> {
        if self.device.is_none() {
            self.error = None;
            return Ok(self.status());
        }
        self.stop(&Reason::new(
            ReasonCode::Disconnect,
            "入力機器を切断しました",
        ))?;
        Ok(self.status())
    }

    fn send_neutral(&mut self, reason: NeutralReason) -> std::io::Result<()> {
        let Some(dev) = &mut self.device else {
            return Ok(());
        };
        self.state = State::neutral(dev.protocol);
        let (sent, result) = dev.send(&self.state);
        self.log.executed(
            ExecutionSource::Neutral { reason },
            sent,
            &self.state,
            &result,
        );
        result
    }
    fn neutral_or_disconnect(&mut self, reason: NeutralReason) -> Result<()> {
        self.send_neutral(reason).map_err(|e| {
            self.fault(Reason::new(ReasonCode::WriteFailed, e.to_string()));
            Error::new(crate::Code::DeviceError, e)
        })
    }
    fn stop(&mut self, reason: &Reason) -> Result<Cancelled> {
        // ニュートラル送信を、結果通知の直列化より先に行う。
        self.neutral_or_disconnect(NeutralReason::End(reason.code))?;
        let result = self.clear(reason);
        if matches!(reason.code, ReasonCode::Disconnect | ReasonCode::Shutdown)
            && let Some(device) = self.device.take()
        {
            self.log
                .info(format_args!("input disconnected: {}", device.name));
        }
        Ok(result)
    }
    fn fault(&mut self, reason: Reason) {
        self.log
            .error(format_args!("input disconnected: {}", reason.detail));
        // 復帰は一度だけ試す。失敗しても元の原因を残して切断する。
        let _ = self.send_neutral(NeutralReason::Recovery);
        self.device = None;
        self.clear(&reason);
        self.error = Some(reason.detail);
    }

    fn schedule(
        &mut self,
        prepared: command::Prepared,
        sync: Option<oneshot::Sender<Report>>,
    ) -> Result<Receipt> {
        let dev = self.device.as_ref().ok_or_else(disconnected)?;
        let accepted = now();
        let args = self.log.request_args(prepared.request());
        let plan = prepared.plan(accepted, dev.protocol, self.max_pending - self.queue.len())?;
        let id = self.next;
        self.next += 1;
        let total = plan.actions.len();
        let (report, _) = watch::channel(Report {
            request_id: id,
            start_us: plan.start,
            total,
            status: Status::Pending,
            sent: 0,
            sent_us: vec![],
            reason: None,
        });
        self.live.insert(id, Job { report, sync });
        let receipt = Receipt {
            request_id: id,
            start_us: plan.start,
        };
        if let Some(args) = args {
            self.log.accepted(&receipt, accepted, &dev.name, args);
        }
        for (i, (time, cmd)) in plan.actions.into_iter().enumerate() {
            self.queue.insert((time, id, i), cmd);
        }
        Ok(receipt)
    }
    fn send_next(&mut self) {
        let ((time, id, index), cmd) = self.queue.pop_first().unwrap();
        cmd.apply(&mut self.state);
        let (sent, result) = self.device.as_mut().unwrap().send(&self.state);
        self.log.executed(
            ExecutionSource::Scheduled {
                id,
                index,
                scheduled_us: time,
            },
            sent,
            &self.state,
            &result,
        );
        if let Err(e) = result {
            let reason = Reason::new(ReasonCode::WriteFailed, e.to_string());
            self.finish(id, Status::Failed, Some(reason.clone()));
            self.fault(reason);
            return;
        }
        let job = &self.live[&id];
        job.report.send_modify(|report| {
            report.sent_us.push(sent);
            report.sent += 1;
            report.status = if report.sent == report.total {
                Status::Completed
            } else {
                Status::Running
            };
        });
        let done = {
            let r = job.report.borrow();
            r.sent == r.total
        };
        if done {
            self.finish(id, Status::Completed, None);
        }
    }
    fn cancel(&mut self, id: u64) -> Result<watch::Receiver<Report>> {
        let result = self.result(id)?;
        if self.live.contains_key(&id) {
            self.queue.retain(|&(_, job, _), _| job != id);
            self.finish(
                id,
                Status::Cancelled,
                Some(Reason::new(
                    ReasonCode::Cancel,
                    "この要求の予約を取り消しました",
                )),
            );
        }
        Ok(result)
    }

    fn result(&self, id: u64) -> Result<watch::Receiver<Report>> {
        if let Some(job) = self.live.get(&id)
            && job.sync.is_none()
        {
            return Ok(job.report.subscribe());
        }
        self.saved.get(&id).cloned().ok_or_else(missing)
    }
    fn finish(&mut self, id: u64, status: Status, reason: Option<Reason>) {
        let job = self.live.remove(&id).unwrap();
        if !matches!(status, Status::Completed) {
            job.report.send_modify(|r| {
                r.status = status;
                r.reason = reason;
            });
        }
        if let Some(reply) = job.sync {
            let _ = reply.send(job.report.borrow().clone());
        } else {
            self.saved.insert(id, job.report.subscribe());
            self.completion_order.push_back(id);
            if self.completion_order.len() > self.history {
                self.saved
                    .remove(&self.completion_order.pop_front().unwrap());
            }
        }
    }
    fn clear(&mut self, reason: &Reason) -> Cancelled {
        self.queue.clear();
        let cancelled = self.live.len();
        while let Some((&id, job)) = self.live.first_key_value() {
            let status = if reason.code == ReasonCode::WriteFailed && job.report.borrow().sent > 0 {
                Status::Failed
            } else {
                Status::Cancelled
            };
            self.finish(id, status, Some(reason.clone()));
        }
        Cancelled { cancelled }
    }
}
