//! 同じ接続世代の読者はエンコーダーを共有する。遅れた読者は次のキーフレームから再開する。
use super::*;
#[cfg(windows)]
pub(super) mod native;
#[cfg(test)]
mod tests;
use moq_mux::{
    codec::h264,
    container::{Frame as Sample, fmp4::Muxer},
};
use moq_net::{Timescale, Timestamp, bandwidth::Rate};
use moq_video::{
    Color, FrameRate, I420, Size, Surface,
    encode::{Backend, Config, Encoder},
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::sync::broadcast::{self, error::RecvError};
use yuv::{
    BufferStoreMut::Borrowed, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix,
};

type EncodeResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug)]
struct Fragment {
    init: Bytes,
    key: bool,
    bytes: Bytes,
}

#[derive(Default)]
pub(super) struct Hub {
    #[cfg(windows)]
    native: std::sync::OnceLock<native::Feed>,
    sender: Mutex<Option<broadcast::WeakSender<Fragment>>>,
    cut: AtomicBool,
    #[cfg(test)]
    mock: std::sync::OnceLock<tests::Mock>,
}

// 最後の購読解除を圧縮側が検知した後は、送信側が残っていても再利用できない。
// 参加を先に登録すると、他の購読者がいることを確認してから受信者数が 0 になる隙がない。
fn join(tx: broadcast::Sender<Fragment>) -> Option<broadcast::Receiver<Fragment>> {
    let rx = tx.subscribe();
    (tx.receiver_count() > 1).then_some(rx)
}

fn receiver(track: Arc<Track>, video: Video, log: Arc<Log>) -> broadcast::Receiver<Fragment> {
    let mut sender = track.h264.sender.lock().unwrap();
    if let Some(rx) = sender
        .as_ref()
        .and_then(|weak| weak.upgrade())
        .and_then(join)
    {
        track.h264.cut.store(true, Ordering::Relaxed);
        rx
    } else {
        let (tx, rx) = broadcast::channel(4);
        *sender = Some(tx.downgrade());
        let source = track.clone();
        #[cfg(test)]
        if let Some(mock) = track.h264.mock.get() {
            mock.start(source, tx);
            return rx;
        }
        tokio::task::spawn_blocking(move || {
            if let Err(e) = encode(source, video, tx) {
                log.error(format_args!("H.264 配信を終了しました: {e}"));
            }
        });
        rx
    }
}

pub(super) async fn subscribe(
    track: Arc<Track>,
    video: Video,
    timeout: Duration,
    log: Arc<Log>,
) -> Result<impl Stream<Item = std::result::Result<Bytes, std::convert::Infallible>>> {
    start(receiver(track, video, log), timeout).await
}

async fn start(
    mut rx: broadcast::Receiver<Fragment>,
    timeout: Duration,
) -> Result<impl Stream<Item = std::result::Result<Bytes, std::convert::Infallible>>> {
    // HTTP の成功を返す前に、途中参加でも復号を始められることを確認する。
    let first = tokio::time::timeout(timeout, async {
        loop {
            match rx.recv().await {
                Ok(f) if f.key => return Ok(f),
                Err(RecvError::Closed) => {
                    return Err(Error::new(
                        crate::Code::DeviceError,
                        "H.264 配信を開始できません",
                    ));
                }
                _ => (),
            }
        }
    })
    .await
    .map_err(|_| {
        Error::new(
            crate::Code::DeviceError,
            "H.264 配信の開始がタイムアウトしました",
        )
    })??;
    Ok(async_stream::stream! {
        yield Ok(first.init);
        yield Ok(first.bytes);
        let mut wait_key = false;
        loop {
            match rx.recv().await {
                Ok(f) if !wait_key || f.key => {
                    wait_key = false;
                    yield Ok(f.bytes);
                }
                Ok(_) => (),
                Err(RecvError::Lagged(_)) => wait_key = true,
                Err(RecvError::Closed) => break,
            }
        }
    })
}

fn convert(frame: &Frame) -> EncodeResult<moq_video::Frame> {
    let (width, height) = (frame.width, frame.height);
    let size = Size::new(width, height);
    let mut data = vec![0; I420::len(size)?];
    let (y, uv) = data.split_at_mut((width * height) as usize);
    let (u, v) = uv.split_at_mut(uv.len() / 2);
    yuv::bgr_to_yuv420(
        &mut YuvPlanarImageMut {
            width,
            height,
            y_plane: Borrowed(y),
            y_stride: width,
            u_plane: Borrowed(u),
            u_stride: width.div_ceil(2),
            v_plane: Borrowed(v),
            v_stride: width.div_ceil(2),
        },
        &frame.bgr,
        width * 3,
        YuvRange::Limited,
        YuvStandardMatrix::Bt709,
        YuvConversionMode::Balanced,
    )?;
    let pixels = I420::new(size, data)?.with_color(Color::BT709);
    Ok(moq_video::Frame::new(
        Timestamp::from_micros(frame.at_us.try_into()?)?,
        Surface::I420(pixels),
    ))
}

fn encode(track: Arc<Track>, video: Video, tx: broadcast::Sender<Fragment>) -> EncodeResult<()> {
    let mut config = Config::new(video.width, video.height, FrameRate::from_f64(video.fps)?);
    config.backend = Backend::Hardware;
    config.codec = match video.stream.codec {
        crate::config::Codec::H264 => moq_video::encode::Codec::H264,
    };
    config.bitrate = Some(Rate::from_bps(video.stream.bitrate_bps.into()));
    config.color = Some(Color::BT709);
    #[cfg(windows)]
    let feed = track.h264.native.get();
    #[cfg(windows)]
    if let Some(feed) = feed {
        config.color = Some(feed.color);
    }
    config.join = Duration::from_secs(1);
    let mut encoder = Encoder::new(&config)?;
    let mut mp4 = Mp4::new(video.fps)?;
    let mut cursor = 0;
    let mut pending = VecDeque::new();
    let max_pending = (video.fps.ceil() as usize).clamp(2, 240);
    let mut change = track.changed.subscribe();
    let runtime = tokio::runtime::Handle::current();
    #[cfg(windows)]
    let mut source = match feed {
        Some(f) => Some((f, f.tx.upgrade().ok_or("取得終了")?.subscribe())),
        None => None,
    };
    let mut bgr = || -> EncodeResult<_> {
        let Some((seq, frame)) = track.latest_video(cursor) else {
            runtime.block_on(async {
                tokio::select! {
                    _ = change.changed() => (),
                    _ = tx.closed() => (),
                }
            });
            return Ok(None);
        };
        cursor = seq;
        Ok(Some((seq, frame.at_us, convert(&frame)?)))
    };
    while tx.receiver_count() > 0 && !track.closed() {
        #[cfg(windows)]
        let next = if let Some((feed, rx)) = &mut source {
            let raw = runtime.block_on(async {
                tokio::select! {
                    frame = rx.recv() => Some(frame),
                    _ = track.stopped.cancelled() => None,
                    _ = tx.closed() => None,
                }
            });
            match raw {
                Some(Ok(raw)) => Some((raw.seq, raw.at, feed.prepare(raw)?)),
                Some(Err(RecvError::Lagged(_))) => continue,
                _ => break,
            }
        } else {
            bgr()?
        };
        #[cfg(not(windows))]
        let next = bgr()?;
        let Some((seq, at_us, input)) = next else {
            continue;
        };
        if track.h264.cut.swap(false, Ordering::Relaxed)
            && encoder.applied().cut
            && mp4.mux.is_some()
        {
            encoder.cut()?;
        }
        pending.push_back((seq, Timestamp::from_micros(at_us.try_into()?)?));
        if pending.len() > max_pending {
            return Err("エンコーダーの未出力フレーム数が上限を超えました".into());
        }
        encoder.encode(&input)?;
        while let Some(output) = encoder.receive()? {
            // MFT はレート制御で入力を間引くことがある。古い連番だけを捨て、逆順の出力は拒否する。
            while pending
                .front()
                .is_some_and(|(_, at)| *at < output.timestamp)
            {
                pending.pop_front();
            }
            let (n, at) = pending.pop_front().ok_or("未投入の出力")?;
            if output.timestamp != at {
                return Err("H.264 の出力時刻が入力順と一致しません".into());
            }
            if tx.send(mp4.fragment(n as u32, output)?).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

struct Mp4 {
    avc: h264::Avc1,
    fps: f64,
    duration: Timestamp,
    mux: Option<(Muxer, Bytes)>,
}
impl Mp4 {
    fn new(fps: f64) -> EncodeResult<Self> {
        // 次の画像を待たず、表示時間だけを公称周期から µs 単位に丸める。
        Ok(Self {
            avc: h264::Avc1::new(),
            fps,
            duration: Timestamp::from_micros((1_000_000.0 / fps).round() as u64)?,
            mux: None,
        })
    }
    fn fragment(
        &mut self,
        sequence: u32,
        output: moq_video::encode::Encoded,
    ) -> EncodeResult<Fragment> {
        let payload = self
            .avc
            .transform(output.payload)?
            .ok_or("AVC サンプルなし")?;
        if self.mux.is_none() {
            let mut info = h264::config(self.avc.avcc().ok_or("avcC なし")?)?;
            info.framerate = Some(self.fps);
            let m = Muxer::video(&info)?.with_timescale(Timescale::MICRO)?;
            let init = m.init()?.ok_or("初期化セグメントなし")?;
            self.mux = Some((m, init));
        }
        let (m, init) = self.mux.as_ref().unwrap();
        let key = output.keyframe;
        let sample = Sample::new(output.timestamp, payload)
            .with_keyframe(key)
            .with_duration(self.duration);
        let bytes = m.fragment(sequence, &[sample], None)?;
        Ok(Fragment {
            init: init.clone(),
            key,
            bytes,
        })
    }
}
