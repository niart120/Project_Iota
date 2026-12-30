//! 物理接続ごとの配信先と終了通知。同期 I/O は取得スレッドだけが実行する。
use super::*;
use std::thread;

#[derive(Clone)]
struct WorkerExit {
    at: Instant,
    result: Result<()>,
}

// Source は物理接続。Ponkan だけが同時に二つの Track を配信する。
pub(super) struct Source {
    pub(super) device: String,
    feeds: Mutex<Feeds>,
    log: std::sync::Weak<Log>,
    done: watch::Receiver<Option<WorkerExit>>,
}

#[derive(Default)]
struct Feeds {
    tracks: [Option<Arc<Track>>; 2],
    ponkan_ready: bool,
}

impl Source {
    pub(super) fn finished(&self) -> bool {
        self.done.borrow().is_some()
    }

    pub(super) fn releasing(&self) -> bool {
        !self.finished() && self.stopped()
    }

    pub(super) fn timeout(&self) -> Error {
        Error::new(
            crate::Code::ReleaseTimeout,
            format!("{} の解放待ちがタイムアウトしました", self.device),
        )
    }

    fn released_by(&self, exit: &WorkerExit, deadline: Instant) -> Result<()> {
        if exit.at >= deadline {
            Err(self.timeout())
        } else {
            exit.result.clone()
        }
    }

    async fn wait_for_exit(&self) -> Result<WorkerExit> {
        let mut done = self.done.clone();
        let exit = done.wait_for(Option::is_some).await.map_err(|_| {
            let detail = "取得スレッドの終了結果がありません";
            if let Some(log) = self.log.upgrade() {
                log.error(format_args!("{}: {detail}", self.device));
            }
            Error::new(crate::Code::DeviceError, detail)
        })?;
        Ok(exit.as_ref().unwrap().clone())
    }

    pub(super) async fn wait(&self) -> Result<()> {
        self.wait_for_exit().await?.result
    }

    pub(super) async fn wait_until(&self, deadline: Instant, slots: &Mutex<Slots>) -> Result<()> {
        let exit = match tokio::time::timeout_at(deadline, self.wait_for_exit()).await {
            Ok(result) => result?,
            Err(_) => {
                // 期限直前に finish がロック内で結果を確定し、通知中の可能性がある。
                let _slots = slots.lock().unwrap();
                self.done.borrow().clone().ok_or_else(|| self.timeout())?
            }
        };
        self.released_by(&exit, deadline)
    }

    pub(super) fn log_disconnect(&self, kind: Kind) {
        if let Some(log) = self.log.upgrade() {
            log.info(format_args!("disconnect {} {}", kind.name(), self.device));
        }
    }

    fn open_track(&self, track: &Track, format: Format) {
        track.open_with(format, || {
            if let Some(log) = self.log.upgrade() {
                let kind = match format {
                    Format::Video { .. } => Kind::Video,
                    Format::Audio(_) => Kind::Audio,
                };
                log.info(format_args!("connect {} {}", kind.name(), self.device));
            }
        });
    }

    pub(super) fn attach(&self, kind: Kind, track: Arc<Track>) -> Result<()> {
        let mut feeds = self.feeds.lock().unwrap();
        if feeds.tracks[kind.other() as usize]
            .as_ref()
            .is_none_or(|other| other.closed())
        {
            return Err(releasing());
        }
        if feeds.ponkan_ready {
            self.open_track(&track, ponkan::format(kind))
        }
        feeds.tracks[kind as usize] = Some(track);
        Ok(())
    }
    pub(super) fn open_ponkan(&self) {
        let mut feeds = self.feeds.lock().unwrap();
        feeds.ponkan_ready = true;
        for kind in [Kind::Video, Kind::Audio] {
            if let Some(t) = &feeds.tracks[kind as usize] {
                self.open_track(t, ponkan::format(kind));
            }
        }
    }
    pub(super) fn track(&self, kind: Kind) -> Option<Arc<Track>> {
        self.feeds.lock().unwrap().tracks[kind as usize]
            .clone()
            .filter(|t| !t.closed())
    }
    pub(super) fn stopped(&self) -> bool {
        self.feeds
            .lock()
            .unwrap()
            .tracks
            .iter()
            .flatten()
            .all(|t| t.closed())
    }
}

#[derive(Clone)]
pub(super) struct Sink {
    pub(super) source: Arc<Source>,
    pub(super) kind: Kind,
    pub(super) mode: VideoMode,
    done: watch::Sender<Option<WorkerExit>>,
}
impl Sink {
    pub(super) fn new(
        device: &str,
        kind: Kind,
        track: Arc<Track>,
        log: std::sync::Weak<Log>,
    ) -> Self {
        let mut feeds = Feeds::default();
        feeds.tracks[kind as usize] = Some(track);
        let (done, rx) = watch::channel(None);
        let source = Arc::new(Source {
            device: device.to_owned(),
            feeds: Mutex::new(feeds),
            log,
            done: rx,
        });
        Self {
            source,
            kind,
            done,
            mode: VideoMode::default(),
        }
    }

    pub(super) fn spawn(self, media: &Media) {
        // 機器を開く代わりにテスト側で初期化と終了の順序を制御する。
        #[cfg(test)]
        if let Some(workers) = &media.test_workers {
            workers.send(self).unwrap();
            return;
        }
        let owner = media.clone();
        // spawn の失敗時だけ呼び出し元が終了を通知する。
        let worker = self.clone();
        if let Err(e) = thread::Builder::new()
            .name(format!("capture-{}", self.kind.name()))
            .spawn(move || {
                let result = std::panic::catch_unwind(|| worker.run(&owner))
                    .unwrap_or_else(|_| Err("取得スレッドが異常終了しました".into()));
                worker.finish(&owner, result);
            })
        {
            self.finish(media, Err(e.to_string()));
        }
    }

    // 実ハンドルが破棄された後、または起動失敗時に実行。要求の寿命には依存しない。
    pub(super) fn finish(self, media: &Media, result: std::result::Result<(), String>) {
        let mut slots = media.slots.lock().unwrap();
        for track in self.source.feeds.lock().unwrap().tracks.iter().flatten() {
            track.close(result.as_ref().err().cloned());
        }
        let exit = WorkerExit {
            at: Instant::now(),
            result: result.map_err(|e| Error::new(crate::Code::DeviceError, e)),
        };
        if let Err(e) = &exit.result {
            // Ponkan は取得開始時の系統が後から切断されても同じ取得元を共有する。
            let prefix = if ponkan::valid_device(&self.source.device) {
                ""
            } else if self.kind == Kind::Video {
                "video "
            } else {
                "audio "
            };
            media
                .log
                .error(format_args!("{prefix}{}: {}", self.source.device, e.detail));
        }
        slots.release(&self.source, &exit, &media.log);
        self.done.send_replace(Some(exit));
    }

    pub(super) fn stopped(&self) -> bool {
        self.source.stopped()
    }
    pub(super) fn open(&self, format: Format) {
        if let Some(t) = self.source.track(self.kind) {
            self.source.open_track(&t, format)
        }
    }
    pub(super) fn push(&self, at_us: i64, data: Bytes) {
        if let Some(t) = self.source.track(self.kind) {
            t.push(at_us, data)
        }
    }
    fn run(&self, media: &Media) -> std::result::Result<(), String> {
        if self.stopped() {
            return Ok(());
        }
        let device = self.source.device.as_str();
        if device == "mock" {
            mock::run(self, media.mock);
            Ok(())
        } else if ponkan::valid_device(device) {
            ponkan::run(device, self, &media.ponkan_scan)
        } else {
            match self.kind {
                #[cfg(windows)]
                Kind::Video => {
                    camera::run(device, self, Duration::from_micros(media.timeout_us as u64))
                }
                #[cfg(windows)]
                Kind::Audio => wasapi::run(device, self),
                #[cfg(target_os = "linux")]
                Kind::Video => camera::run(device, self),
                #[cfg(target_os = "linux")]
                Kind::Audio => alsa_capture::run(device, self),
            }
        }
    }
}

impl Slots {
    fn release(&mut self, source: &Arc<Source>, exit: &WorkerExit, log: &Log) {
        for kind in [Kind::Video, Kind::Audio] {
            let slot = &mut self.sessions[kind as usize];
            let Some(session) = slot else { continue };
            if !Arc::ptr_eq(source, &session.source) {
                continue;
            }
            // 自然終了・途絶時は機器名と原因を残す。明示切断の成功時だけ空きに戻す。
            let Some(deadline) = session.release_by.take() else {
                continue;
            };
            match source.released_by(exit, deadline) {
                Ok(()) => {
                    source.log_disconnect(kind);
                    *slot = None;
                }
                Err(e) => {
                    session.track.release_error(&e.detail);
                    if e.code == crate::Code::ReleaseTimeout {
                        log.error(&e.detail);
                    }
                }
            }
        }
    }
}
