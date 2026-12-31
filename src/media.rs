//! 機器を所有するスレッドと、再接続をまたがない配信・観測。
#[cfg(target_os = "linux")]
mod alsa_capture;
#[cfg_attr(target_os = "linux", path = "media/v4l2.rs")]
mod camera;
mod convert;
mod mock;
mod modes;
mod video_stream;
pub(crate) use modes::generic as generic_video;
pub use modes::{VideoMode, VideoModes};
mod pcm;
mod picture;
mod ponkan;
mod source;
#[cfg(test)]
mod tests;
mod track;
#[cfg(windows)]
mod wasapi;
#[cfg(windows)]
mod win;

use crate::listing::Listing;
use crate::{Error, Log, Result, now};
use bytes::Bytes;
use futures_util::Stream;
use pcm::{Pcm, SampleFormat, SampleRate};
#[cfg(test)]
use picture::fit;
use picture::swap_rb;
pub use picture::{Frame, Image, ImageFormat};
use serde::Serialize;
use source::{Sink, Source};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};
use track::{Format, Track};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

impl Kind {
    fn other(self) -> Self {
        match self {
            Self::Video => Self::Audio,
            Self::Audio => Self::Video,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[schemars(rename = "DetectedDevice")]
pub struct Device {
    #[schemars(length(min = 1))]
    pub device: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema, Default)]
pub struct Devices {
    pub devices: Vec<Device>,
    /// 一部の取得方式で列挙に失敗した場合の警告一覧。空配列なら警告なし。
    pub warnings: Vec<String>,
}

impl Devices {
    fn append(&mut self, source: &str, result: std::result::Result<Vec<Device>, String>) {
        match result {
            Ok(items) => self.devices.extend(items),
            Err(error) => self.warnings.push(format!("{source}: {error}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MediaStatus {
    Disconnected,
    Connecting,
    Connected,
    Releasing,
    Failed,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[schemars(rename = "{F}Status")]
pub struct Status<F = StreamFormat> {
    device: Option<String>,
    /// 機器の接続状態。connected のときだけ format が入る。connecting と releasing では完了を待つ。
    status: MediaStatus,
    /// 直近の異常内容。解放中も保持する。failed の場合は原因を確認してから明示的に再接続する。
    error: Option<String>,
    format: Option<F>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            device: None,
            status: MediaStatus::Disconnected,
            error: None,
            format: None,
        }
    }
}
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum StreamFormat {
    Video(Video),
    Audio(Audio),
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Video {
    #[serde(serialize_with = "crate::ids::serialize_generation")]
    #[schemars(with = "String", length(min = 1))]
    /// 取得元の接続世代。再接続やサーバー再起動で変わる不透明な文字列。
    generation: u64,
    #[schemars(range(min = 1,max=u32::MAX))]
    width: u32,
    #[schemars(range(min = 1,max=u32::MAX))]
    height: u32,
    #[schemars(extend("exclusiveMinimum" = 0))]
    /// 公称フレームレート（FPS）。一定周期での送信は保証しない。
    fps: f64,
    pixel_format: PixelFormat,
    #[serde(flatten)]
    stream: crate::config::VideoStream,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
enum PixelFormat {
    Bgr24,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Audio {
    #[serde(serialize_with = "crate::ids::serialize_generation")]
    #[schemars(with = "String", length(min = 1))]
    /// 取得元の接続世代。再接続やサーバー再起動で変わる不透明な文字列。
    generation: u64,
    #[serde(flatten)]
    pcm: Pcm,
}

pub fn valid_device(kind: Kind, device: &str) -> bool {
    if device == "mock" || ponkan::valid_device(device) {
        return true;
    }
    match kind {
        Kind::Video => camera::valid_device(device),
        #[cfg(windows)]
        Kind::Audio => wasapi::valid_device(device),
        #[cfg(target_os = "linux")]
        Kind::Audio => alsa_capture::valid_device(device),
    }
}

fn disconnected() -> Error {
    Error::new(crate::Code::Disconnected, "取得元が未接続です")
}

fn releasing() -> Error {
    Error::new(crate::Code::DeviceReleasing, "前の取得元を解放中です")
}

#[derive(Clone)]
pub struct Media {
    slots: Arc<Mutex<Slots>>,
    // 汎用機器の列挙や入力を待たせず、両系統の D3XX 列挙だけを直列化する。
    ponkan_scan: Arc<Mutex<()>>,
    monitors: tokio_util::task::TaskTracker,
    #[cfg(test)]
    test_workers: Option<std::sync::mpsc::Sender<Sink>>,
    mock: (u32, u32, u32),
    timeout_us: i64,
    buffer_us: i64,
    log: Arc<Log>,
}

#[derive(Default)]
struct Slots {
    stream: crate::config::VideoStream,
    generation: u64,
    sessions: [Option<Session>; 2],
    listings: [Listing<Devices>; 2],
    mode_scan: (String, Listing<modes::Scan>),
    shutdown: bool,
}

#[derive(Clone)]
struct Session {
    source: Arc<Source>,
    track: Arc<Track>,
    // 最後の系統に対する最初の明示切断で一度だけ設定する。
    release_by: Option<Instant>,
}

impl Slots {
    // 予約と物理接続の共有判定は同じロックの下で行う。I/O は開始しない。
    fn reserve(
        &mut self,
        kind: Kind,
        device: &str,
        buffer_us: i64,
        log: std::sync::Weak<Log>,
    ) -> Result<(Session, Option<Sink>)> {
        if self.shutdown {
            return Err(Error::shutting_down());
        }
        if kind == Kind::Video && self.mode_scan.0 == device && self.mode_scan.1.running() {
            return Err(releasing());
        }
        if let Some(current) = &self.sessions[kind as usize] {
            if !current.track.closed() {
                return Err(Error::new(
                    crate::Code::AlreadyConnected,
                    "先に現在の取得元を切断してください",
                ));
            }
            if current.source.releasing() {
                return Err(releasing());
            }
        }
        let mut track = Track::new(self.generation + 1, buffer_us);
        track.stream = self.stream;
        let track = Arc::new(track);
        let (source, worker) = if let Some(other) = &self.sessions[kind.other() as usize]
            && ponkan::valid_device(device)
            && ponkan::valid_device(&other.source.device)
            && !other.source.finished()
        {
            if other.source.releasing() {
                return Err(releasing());
            }
            if other.source.device != device {
                return Err(Error::new(
                    crate::Code::AlreadyConnected,
                    "別の Ponkan に切り替えるには使用中の Ponkan を全系統で切断してください",
                ));
            }
            other.source.attach(kind, track.clone())?;
            (other.source.clone(), None)
        } else {
            let sink = Sink::new(device, kind, track.clone(), log);
            (sink.source.clone(), Some(sink))
        };
        self.generation = track.generation;
        let session = Session {
            source,
            track,
            release_by: None,
        };
        self.sessions[kind as usize] = Some(session.clone());
        Ok((session, worker))
    }
}

impl Media {
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        timeout_us: i64,
        audio_buffer_us: i64,
        stream: crate::config::VideoStream,
        log: Arc<Log>,
    ) -> Self {
        Self {
            slots: Arc::new(Mutex::new(Slots {
                stream,
                ..Default::default()
            })),
            ponkan_scan: Arc::default(),
            monitors: tokio_util::task::TaskTracker::new(),
            #[cfg(test)]
            test_workers: None,
            mock: (width, height, fps),
            timeout_us,
            buffer_us: audio_buffer_us,
            log,
        }
    }

    #[cfg(test)]
    fn session(&self, kind: Kind) -> Option<Session> {
        self.slots.lock().unwrap().sessions[kind as usize].clone()
    }

    fn track(&self, kind: Kind) -> Result<Arc<Track>> {
        self.slots.lock().unwrap().sessions[kind as usize]
            .as_ref()
            .map(|s| s.track.clone())
            .ok_or_else(disconnected)
    }

    pub fn status(&self, kind: Kind) -> Status {
        let slots = self.slots.lock().unwrap();
        let Some(s) = &slots.sessions[kind as usize] else {
            return Status::default();
        };
        let mut status = s.track.status(&s.source.device);
        // Track のロックを離してから、共有元を含む再接続可否を reserve と同じ条件で判定する。
        if matches!(
            status.status,
            MediaStatus::Disconnected | MediaStatus::Failed
        ) && s.source.releasing()
        {
            status.status = MediaStatus::Releasing;
        }
        // 要求が途中で消えても、解放中は同じ期限から状態を判定する。
        if s.release_by
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            status
                .error
                .get_or_insert_with(|| s.source.timeout().detail);
        }
        status
    }

    fn subscribe_listing(
        &self,
        kind: Kind,
        enumerate: impl FnOnce() -> Devices + Send + 'static,
    ) -> Result<watch::Receiver<Option<Devices>>> {
        // OS の列挙が戻らなくてもログの送信元を残さない。警告は列挙ごとに一度。
        let log = Arc::downgrade(&self.log);
        let subscription =
            self.slots.lock().unwrap().listings[kind as usize].subscribe(move || {
                let devices = enumerate();
                if let Some(log) = log.upgrade() {
                    for warning in &devices.warnings {
                        log.warn(format_args!("media list: {warning}"));
                    }
                }
                devices
            });
        subscription.map_err(|e| {
            Error::internal(&self.log, "映像・音声機器の列挙を開始できませんでした", e)
        })
    }

    pub async fn list(&self, kind: Kind) -> Result<Devices> {
        let slots = self.slots.clone();
        let scan = self.ponkan_scan.clone();
        let rx = self.subscribe_listing(kind, move || {
            let mut devices = Devices::default();
            #[cfg(target_os = "linux")]
            match kind {
                Kind::Video => devices.append("v4l2", camera::list()),
                Kind::Audio => alsa_capture::list(&mut devices),
            }
            #[cfg(windows)]
            match kind {
                Kind::Video => devices.append("camera", camera::list()),
                Kind::Audio => devices.append("wasapi", wasapi::list()),
            }
            devices.append("ponkan", ponkan::candidates(&slots, &scan, ponkan::list));
            devices
        })?;
        crate::listing::wait(rx, self.timeout_us, &self.log).await
    }

    // 同じ機器に対する予約を全て済ませるまで、期限監視も取得も始めない。
    fn start<const N: usize>(
        &self,
        kinds: [Kind; N],
        device: &str,
        mode: Option<VideoMode>,
    ) -> [Result<Session>; N] {
        let mut slots = self.slots.lock().unwrap();
        let pending = kinds
            .map(|kind| slots.reserve(kind, device, self.buffer_us, Arc::downgrade(&self.log)));
        for (kind, result) in kinds.into_iter().zip(&pending) {
            if let Ok((session, _)) = result {
                self.watch(kind, session);
            }
        }
        drop(slots);

        pending.map(|result| {
            result.map(|(session, worker)| {
                if let Some(mut sink) = worker {
                    sink.mode = mode.clone().unwrap_or_default();
                    sink.spawn(self);
                }
                session
            })
        })
    }

    async fn ready(session: Result<Session>) -> Result<Status> {
        let s = session?;
        s.track.ready(&s.source.device).await
    }

    fn watch(&self, kind: Kind, session: &Session) {
        let track = session.track.clone();
        let timeout_us = self.timeout_us;
        let log = self.log.clone();
        let device = session.source.device.clone();
        self.monitors.spawn(async move {
            let error = format!("{device} ({}) の取得がタイムアウトしました", kind.name());
            if track.watch_timeout(timeout_us, &error).await {
                log.error(&error);
            }
        });
    }

    pub async fn connect_configured(
        &self,
        video: Option<&str>,
        audio: Option<&str>,
        mode: Option<VideoMode>,
    ) {
        let report = |kind: Kind, result: Result<Status>| {
            if let Err(e) = result
                && e.code != crate::Code::DeviceError
            {
                self.log.error(format_args!("{kind:?}: {}", e.detail))
            }
        };
        if let Some(id) = video
            && audio == Some(id)
            && ponkan::valid_device(id)
        {
            let [video, audio] = self.start([Kind::Video, Kind::Audio], id, None);
            report(Kind::Video, Self::ready(video).await);
            report(Kind::Audio, Self::ready(audio).await);
            return;
        }
        for (kind, device) in [(Kind::Video, video), (Kind::Audio, audio)] {
            if let Some(id) = device {
                let result = if kind == Kind::Video {
                    self.connect_mode(kind, id.to_owned(), mode.clone()).await
                } else {
                    self.connect(kind, id.to_owned()).await
                };
                report(kind, result);
            }
        }
    }

    pub async fn disconnect(&self, kind: Kind) -> Result<Status> {
        let (source, deadline) = {
            let mut slots = self.slots.lock().unwrap();
            if slots.shutdown {
                return Err(Error::shutting_down());
            }
            let Some(session) = &mut slots.sessions[kind as usize] else {
                return Ok(Status::default());
            };
            session.track.close(None);
            if session.source.finished() || !session.source.stopped() {
                // 異常の明示クリア、または共有元の片側だけの切断。
                session.source.log_disconnect(kind);
                slots.sessions[kind as usize] = None;
                return Ok(Status::default());
            }
            let deadline = *session.release_by.get_or_insert_with(|| {
                Instant::now() + Duration::from_micros(self.timeout_us as u64)
            });
            (session.source.clone(), deadline)
        };

        // 新しい世代が既に接続していても、対象の取得元の結果だけを返す。
        source.wait_until(deadline, &self.slots).await?;
        Ok(Status::default())
    }

    pub async fn connect(&self, kind: Kind, device: String) -> Result<Status> {
        self.connect_mode(kind, device, None).await
    }
    pub async fn connect_mode(
        &self,
        kind: Kind,
        device: String,
        mode: Option<VideoMode>,
    ) -> Result<Status> {
        if mode.is_some() && (kind != Kind::Video || !modes::generic(&device)) {
            return Err(
                crate::operations::invalid("mode は汎用映像機器だけに指定できます").at("/mode"),
            );
        }
        if !valid_device(kind, &device) {
            return Err(Error::new(
                crate::Code::InvalidArgument,
                "機器一覧から取得した device を指定してください",
            )
            .at("/device"));
        }
        let [session] = self.start([kind], &device, mode);
        Self::ready(session).await
    }
    pub async fn shutdown_all(&self) -> Result<()> {
        let sessions = {
            let mut slots = self.slots.lock().unwrap();
            slots.shutdown = true;
            std::mem::take(&mut slots.sessions).map(|s| s.filter(|s| !s.source.finished()))
        };
        for session in sessions.iter().flatten() {
            session.track.close(None);
        }
        // start は slots のロック下でのみ監視を起動する。以降は追加されない。
        self.monitors.close();
        // 両方の停止を指示済み。共有する Ponkan の解放は一度だけ待つ。
        let mut result = Ok(());
        let mut previous = None;
        for session in sessions.iter().flatten() {
            let source = &session.source;
            if previous.is_some_and(|p| Arc::ptr_eq(p, source)) {
                continue;
            }
            // 一方で失敗しても残りの取得元と監視の終了を待つ。
            let released = source.wait().await;
            if released.is_ok() {
                // 取得元は一つでも、接続と同じく系統ごとに記録する。
                for kind in [Kind::Video, Kind::Audio] {
                    if sessions[kind as usize]
                        .as_ref()
                        .is_some_and(|s| Arc::ptr_eq(&s.source, source))
                    {
                        source.log_disconnect(kind);
                    }
                }
            }
            result = result.and(released);
            previous = Some(source);
        }
        self.monitors.wait().await;
        result
    }
    pub fn format(&self, kind: Kind) -> Result<StreamFormat> {
        self.track(kind)?.format()
    }

    pub async fn snapshot(&self, after_us: Option<i64>, wait_us: i64) -> Result<(u64, Frame)> {
        let track = self.track(Kind::Video)?;
        let picture = track.frame(after_us, wait_us).await?;
        Ok((track.generation, picture))
    }

    pub async fn stream(
        &self,
        kind: Kind,
        generation: Option<u64>,
    ) -> Result<(
        u64,
        &'static str,
        impl Stream<Item = std::result::Result<Bytes, std::convert::Infallible>>
        + Send
        + 'static
        + use<>,
    )> {
        let track = self.track(kind)?;
        let format = track.format()?;
        let actual = track.generation;
        if generation.is_some_and(|g| g != actual) {
            return Err(Error::new(
                crate::Code::FormatChanged,
                "指定された接続世代が現在の世代と一致しません。形式を再取得してください",
            ));
        }
        if let StreamFormat::Video(video) = format {
            let stream = video_stream::subscribe(
                track,
                video,
                Duration::from_micros(self.timeout_us as u64),
                self.log.clone(),
            )
            .await?;
            return Ok((
                actual,
                "video/mp4",
                futures_util::future::Either::Left(stream),
            ));
        }
        let mut change = track.changed.subscribe();
        let mut cursor = track.cursor();
        let stream = async_stream::stream! {
            loop {
                if let Some(bytes) = track.next(&mut cursor) {
                    yield Ok(bytes);
                } else if track.closed() || change.changed().await.is_err() {
                    break;
                }
            }
        };
        Ok((
            actual,
            "application/octet-stream",
            futures_util::future::Either::Right(stream),
        ))
    }
}
