use super::*;
use futures_util::StreamExt;

// 圧縮器だけを置き換える。HTTP の送信停滞試験では大きな断片をそのまま送る。
#[derive(Debug)]
pub(super) enum Mock {
    Pass,
    Fail,
}

impl Hub {
    pub(in crate::media) fn mock_encoder(&self) {
        self.mock.set(Mock::Pass).unwrap();
    }
    pub(in crate::media) fn fail_encoder(&self) {
        self.mock.set(Mock::Fail).unwrap();
    }
}
impl Mock {
    pub(super) fn start(&self, track: Arc<Track>, tx: broadcast::Sender<Fragment>) {
        if matches!(self, Self::Fail) {
            return;
        }
        tokio::spawn(async move {
            let mut change = track.changed.subscribe();
            let mut cursor = 0;
            while !track.closed() {
                if let Some((seq, frame)) = track.latest_video(cursor) {
                    cursor = seq;
                    let _ = tx.send(Fragment {
                        init: Bytes::from_static(b"init"),
                        key: true,
                        bytes: frame.bgr,
                    });
                }
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = change.changed() => (),
                }
            }
        });
    }
}

#[tokio::test]
async fn join_and_lag_resume_at_keys_with_a_single_init() {
    let (tx, rx) = broadcast::channel(2);
    let send = |n, key| {
        tx.send(Fragment {
            init: Bytes::from_static(b"init"),
            key,
            bytes: Bytes::from(vec![n]),
        })
        .unwrap();
    };
    send(1, false);
    send(2, true);
    let mut body = Box::pin(start(rx, Duration::from_secs(1)).await.unwrap());
    assert_eq!(body.next().await.unwrap().unwrap(), "init");
    assert_eq!(body.next().await.unwrap().unwrap()[0], 2);
    for i in 3..=6 {
        send(i, i == 6);
    }
    assert_eq!(body.next().await.unwrap().unwrap()[0], 6);
    drop(body);
    assert_eq!(tx.receiver_count(), 0);
}

#[test]
fn joining_needs_a_live_subscriber_even_if_the_sender_is_still_alive() {
    let (tx, first) = broadcast::channel(4);
    let second = join(tx.clone()).unwrap();
    drop(first);
    assert_eq!(tx.receiver_count(), 1);
    let candidate = tx.downgrade().upgrade().unwrap();
    drop(second);
    assert!(join(candidate).is_none());
    assert_eq!(tx.receiver_count(), 0);
}

#[test]
#[ignore = "H.264 ハードウェアエンコーダーで 1080p60 を検証"]
fn reopen_hardware_encoder_with_cpu_i420() -> EncodeResult<()> {
    verify_hardware(Codec::H264, b"avc1", b"avcC")
}

#[test]
#[ignore = "H.265 ハードウェアエンコーダーで 1080p60 を検証"]
fn reopen_hevc_hardware_encoder_with_cpu_i420() -> EncodeResult<()> {
    verify_hardware(Codec::H265, b"hvc1", b"hvcC")
}

fn verify_hardware(codec: Codec, entry: &[u8; 4], description: &[u8; 4]) -> EncodeResult<()> {
    let mut config = Config::new(1920, 1080, FrameRate::new(60, 1)?);
    config.codec = codec.into();
    config.backend = Backend::Hardware;
    config.bitrate = Some(Rate::from_bps(16_000_000));
    config.color = Some(Color::BT709);
    let size = Size::new(1920, 1080);
    for _ in 0..2 {
        let mut mp4 = Mp4::new(60., codec)?;
        let mut starts = VecDeque::new();
        let mut encode_us = Vec::new();
        let mut mux_us = Vec::new();
        let mut encoder = Encoder::new(&config)?;
        eprintln!("{} {:?}", encoder.name(), encoder.applied());
        let mut count = 0;
        for i in 0..120 {
            let mut data = vec![128; I420::len(size)?];
            data[..1920 * 1080].fill(60 + i as u8);
            let surface = Surface::I420(I420::new(size, data)?.with_color(Color::BT709));
            let frame = moq_video::Frame::new(Timestamp::from_micros(i * 16_667)?, surface);
            starts.push_back(Instant::now());
            encoder.encode(&frame)?;
            if i == 119 {
                encoder.flush()?;
            }
            while let Some(encoded) = encoder.receive()? {
                let ready = Instant::now();
                encode_us.push(
                    ready
                        .duration_since(starts.pop_front().unwrap())
                        .as_micros(),
                );
                assert!(!encoded.payload.is_empty());
                assert!(count > 0 || encoded.keyframe);
                assert_eq!(encoded.timestamp, Timestamp::from_micros(count * 16_667)?);
                let fragment = mp4.fragment(count as u32 + 1, encoded)?;
                mux_us.push(ready.elapsed().as_micros());
                assert_eq!(&fragment.init[4..8], b"ftyp");
                if count == 0 {
                    assert!(fragment.init.windows(4).any(|w| w == entry));
                    assert!(fragment.init.windows(4).any(|w| w == description));
                }
                assert_eq!(&fragment.bytes[4..8], b"moof");
                count += 1;
            }
        }
        assert_eq!(count, 120);
        for (name, mut samples) in [("encode", encode_us), ("mux", mux_us)] {
            samples.sort_unstable();
            eprintln!("{name} (us) median={} p95={}", samples[59], samples[113]);
        }
    }
    Ok(())
}
