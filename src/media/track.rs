//! 1 世代の配信。映像は最新 1 枚、音声は全読者で共有するサンプル単位のリング。
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy)]
pub(super) enum Format {
    Video { width: u32, height: u32, fps: f64 },
    Audio(Pcm),
}

// 形式と保持データは同じ世代に属し、切断時にまとめて破棄する。
enum Buffer {
    Video {
        width: u32,
        height: u32,
        fps: f64,
        sequence: u64,
        latest: Option<Frame>,
    },
    Audio {
        pcm: Pcm,
        capacity: usize,
        end_bytes: u64,
        packets: VecDeque<(u64, Bytes)>,
    },
}

impl Buffer {
    fn new(format: Format, buffer_us: i64) -> Self {
        match format {
            Format::Video { width, height, fps } => Self::Video {
                width,
                height,
                fps,
                sequence: 0,
                latest: None,
            },
            Format::Audio(pcm) => Self::Audio {
                pcm,
                capacity: pcm.capacity(buffer_us),
                end_bytes: 0,
                packets: VecDeque::new(),
            },
        }
    }
    fn info(&self, generation: u64, stream: crate::config::VideoStream) -> StreamFormat {
        match self {
            Self::Video {
                width, height, fps, ..
            } => StreamFormat::Video(Video {
                generation,
                width: *width,
                height: *height,
                fps: *fps,
                pixel_format: PixelFormat::Bgr24,
                stream,
            }),
            Self::Audio { pcm, .. } => StreamFormat::Audio(Audio {
                generation,
                pcm: *pcm,
            }),
        }
    }
}

pub(super) struct Track {
    pub(super) stream: crate::config::VideoStream,
    pub(super) encoder: video_stream::Hub,
    pub(super) generation: u64,
    buffer_us: i64,
    pub(super) changed: watch::Sender<()>,
    pub(super) stopped: tokio_util::sync::CancellationToken,
    state: Mutex<State>,
}

struct State {
    closed: bool,
    error: Option<String>,
    last: i64,
    buffer: Option<Buffer>,
}

impl Track {
    pub(super) fn new(generation: u64, buffer_us: i64) -> Self {
        Self {
            encoder: Default::default(),
            stream: Default::default(),
            generation,
            buffer_us,
            changed: watch::channel(()).0,
            stopped: tokio_util::sync::CancellationToken::new(),
            state: Mutex::new(State {
                closed: false,
                error: None,
                last: now(),
                buffer: None,
            }),
        }
    }
    #[cfg(test)]
    pub(super) fn open(&self, format: Format) {
        self.open_with(format, || {});
    }

    pub(super) fn open_with(&self, format: Format, connected: impl FnOnce()) {
        let mut s = self.state.lock().unwrap();
        if !s.closed && s.buffer.is_none() {
            s.buffer = Some(Buffer::new(format, self.buffer_us));
            // 切断や接続待ちの再開よりも先に、成立した接続だけを記録する。
            connected();
            s.last = now();
            self.changed.send_replace(());
        }
    }
    pub(super) fn push(&self, at_us: i64, data: Bytes) {
        let mut s = self.state.lock().unwrap();
        if data.is_empty() {
            return;
        }
        let State { buffer, last, .. } = &mut *s;
        let Some(buffer) = buffer else { return };
        *last = now();
        match buffer {
            Buffer::Video {
                width,
                height,
                sequence,
                latest,
                ..
            } => {
                if latest.as_ref().is_some_and(|pic| pic.at_us > at_us) {
                    return;
                }
                *latest = Some(Frame {
                    at_us,
                    width: *width,
                    height: *height,
                    bgr: data,
                });
                *sequence += 1;
            }
            Buffer::Audio {
                capacity,
                end_bytes,
                packets,
                ..
            } => {
                let start = *end_bytes;
                *end_bytes += data.len() as u64;
                packets.push_back((start, data));
                let floor = end_bytes.saturating_sub(*capacity as u64);
                while let Some((offset, bytes)) = packets.front_mut() {
                    let drop = floor.saturating_sub(*offset) as usize;
                    if drop >= bytes.len() {
                        packets.pop_front();
                    } else {
                        if drop > 0 {
                            *bytes = bytes.slice(drop..);
                            *offset = floor;
                        }
                        break;
                    }
                }
            }
        }
        drop(s);
        self.changed.send_replace(());
    }
    pub(super) fn latest_video(&self, last: u64) -> Option<(u64, Frame)> {
        let s = self.state.lock().unwrap();
        match s.buffer.as_ref()? {
            Buffer::Video {
                sequence,
                latest: Some(frame),
                ..
            } if *sequence > last => Some((*sequence, frame.clone())),
            _ => None,
        }
    }
    pub(super) fn next(&self, cursor: &mut u64) -> Option<Bytes> {
        let s = self.state.lock().unwrap();
        match s.buffer.as_ref()? {
            Buffer::Video { .. } => None,
            Buffer::Audio {
                end_bytes, packets, ..
            } => {
                if *cursor >= *end_bytes {
                    return None;
                }
                let index = packets
                    .partition_point(|(offset, bytes)| offset + bytes.len() as u64 <= *cursor);
                let (offset, bytes) = packets.get(index)?;
                let data = bytes.slice(cursor.saturating_sub(*offset) as usize..);
                *cursor = offset + bytes.len() as u64;
                Some(data)
            }
        }
    }
    pub(super) fn cursor(&self) -> u64 {
        let s = self.state.lock().unwrap();
        match &s.buffer {
            Some(Buffer::Audio { end_bytes, .. }) => *end_bytes,
            _ => 0,
        }
    }
    pub(super) fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }
    pub(super) fn release_error(&self, reason: &str) {
        self.state
            .lock()
            .unwrap()
            .error
            .get_or_insert_with(|| reason.to_owned());
    }
    // 受信と排他したまま途絶を確定する。再接続後に古い監視タスクを残さない。
    pub(super) async fn watch_timeout(&self, timeout_us: i64, reason: &str) -> bool {
        loop {
            let left = {
                let mut s = self.state.lock().unwrap();
                if s.closed {
                    return false;
                }
                let left = timeout_us - (now() - s.last);
                if left <= 0 {
                    self.end(&mut s, Some(reason.to_owned()));
                    return true;
                }
                left
            };
            tokio::select! {
                _ = self.stopped.cancelled() => return false,
                _ = tokio::time::sleep(Duration::from_micros(left as u64)) => {}
            }
        }
    }
    pub(super) fn close(&self, error: Option<String>) {
        let mut s = self.state.lock().unwrap();
        if !s.closed {
            self.end(&mut s, error);
        }
    }
    fn end(&self, s: &mut State, error: Option<String>) {
        s.closed = true;
        s.error = error;
        s.buffer = None;
        self.changed.send_replace(());
        self.stopped.cancel();
    }
    pub(super) fn status(&self, device: &str) -> Status {
        self.status_locked(&self.state.lock().unwrap(), device)
    }
    fn status_locked(&self, s: &State, device: &str) -> Status {
        let format = s
            .buffer
            .as_ref()
            .map(|buffer| buffer.info(self.generation, self.stream));
        Status {
            status: if format.is_some() {
                MediaStatus::Connected
            } else if !s.closed {
                MediaStatus::Connecting
            } else if s.error.is_some() {
                MediaStatus::Failed
            } else {
                MediaStatus::Disconnected
            },
            device: Some(device.into()),
            error: s.error.clone(),
            format,
        }
    }
    pub(super) fn format(&self) -> Result<StreamFormat> {
        let s = self.state.lock().unwrap();
        s.buffer
            .as_ref()
            .map(|buffer| buffer.info(self.generation, self.stream))
            .ok_or_else(disconnected)
    }
    pub(super) async fn ready(&self, device: &str) -> Result<Status> {
        let mut change = self.changed.subscribe();
        loop {
            {
                let s = self.state.lock().unwrap();
                if s.closed {
                    return Err(s
                        .error
                        .as_ref()
                        .map_or_else(disconnected, |e| Error::new(crate::Code::DeviceError, e)));
                }
                if s.buffer.is_some() {
                    return Ok(self.status_locked(&s, device));
                }
            }
            let _ = change.changed().await;
        }
    }
    pub(super) async fn frame(&self, after: Option<i64>, wait_us: i64) -> Result<Frame> {
        let mut change = self.changed.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_micros(wait_us as u64);
        loop {
            {
                let s = self.state.lock().unwrap();
                if s.closed {
                    return Err(disconnected());
                }
                if let Some(Buffer::Video {
                    latest: Some(image),
                    ..
                }) = &s.buffer
                    && after.is_none_or(|t| image.at_us > t)
                {
                    return Ok(image.clone());
                }
                if after.is_none() {
                    return Err(Error::new(
                        crate::Code::NoFrame,
                        "接続後、まだ画像が届いていません",
                    ));
                }
            }
            if wait_us == 0
                || tokio::time::Instant::now() >= deadline
                || tokio::time::timeout_at(deadline, change.changed())
                    .await
                    .is_err()
            {
                return Err(Error::new(
                    crate::Code::FrameNotReady,
                    "指定時刻より後の画像が届きませんでした",
                ));
            }
        }
    }
}
