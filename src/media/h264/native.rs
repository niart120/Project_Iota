//! MF のバッファをロックしている間に静止画を公開し、配信用の画素だけをコピーする。
use super::*;
use crate::media::convert::{self, Pixel};
use std::sync::{Weak, atomic::AtomicU64};

#[derive(Clone)]
pub(super) struct Raw {
    pub seq: u64,
    pub at: i64,
    data: Bytes,
}

pub(in crate::media) struct Tap {
    tx: broadcast::Sender<Raw>,
    sequence: AtomicU64,
    pixel: Pixel,
    size: Size,
    track: Weak<Track>,
}

pub(super) struct Feed {
    pub tx: broadcast::WeakSender<Raw>,
    pub color: Color,
    size: Size,
}

impl Tap {
    pub(in crate::media) fn open(
        track: &Arc<Track>,
        pixel: Pixel,
        color: convert::Color,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if !matches!(pixel, Pixel::Yuyv | Pixel::Nv12)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return None;
        }
        let mut space = match color.matrix {
            YuvStandardMatrix::Bt601 => Color::BT601,
            YuvStandardMatrix::Bt709 => Color::BT709,
            _ => return None,
        };
        if color.range == YuvRange::Full {
            space.range = moq_video::color::Range::Full;
        }
        let (tx, _) = broadcast::channel(1);
        let feed = Feed {
            tx: tx.downgrade(),
            color: space,
            size: Size::new(width, height),
        };
        track.h264.native.set(feed).ok()?;

        Some(Self {
            tx,
            sequence: AtomicU64::new(0),
            pixel,
            size: Size::new(width, height),
            track: Arc::downgrade(track),
        })
    }

    pub(in crate::media) fn publish(&self, at: i64, src: &[u8], bgr: Bytes) -> Option<Bytes> {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        if self.tx.receiver_count() == 0 {
            return Some(bgr);
        }
        let track = self.track.upgrade()?;
        track.push(at, bgr);
        let data = match self.pixel {
            Pixel::Yuyv => yuyv420(src, self.size),
            Pixel::Nv12 => planar(src, self.size),
            _ => unreachable!(),
        };
        let _ = self.tx.send(Raw {
            seq,
            at,
            data: data.into(),
        });
        None
    }
}

impl Feed {
    pub(super) fn prepare(&self, raw: Raw) -> EncodeResult<moq_video::Frame> {
        let surface = Surface::I420(I420::new(self.size, raw.data.into())?.with_color(self.color));
        Ok(moq_video::Frame::new(
            Timestamp::from_micros(raw.at.try_into()?)?,
            surface,
        ))
    }
}

// 入力は pack_locked で全行の有効長を確認し、行末の余白を取り除いた偶数寸法の画像。
fn planar(src: &[u8], size: Size) -> Vec<u8> {
    let luma = (size.width * size.height) as usize;
    let mut dst = vec![0; luma * 3 / 2];
    let (y, uv) = dst.split_at_mut(luma);
    y.copy_from_slice(&src[..luma]);
    let (u, v) = uv.split_at_mut(luma / 4);
    let chroma = &src[luma..];
    for ((src, u), v) in chroma
        .as_chunks::<32>()
        .0
        .iter()
        .zip(u.as_chunks_mut::<16>().0)
        .zip(v.as_chunks_mut::<16>().0)
    {
        for i in 0..16 {
            u[i] = src[2 * i];
            v[i] = src[2 * i + 1];
        }
    }
    for i in (u.len() / 16) * 16..u.len() {
        u[i] = chroma[2 * i];
        v[i] = chroma[2 * i + 1];
    }
    dst
}

fn yuyv420(src: &[u8], size: Size) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if size.width.is_multiple_of(16) {
        return sse2(src, size);
    }
    scalar(src, size)
}

// Windows x64 の SSE2 で 16 画素 × 2 行ずつ読み、輝度分離と色差平均を一度に行う。
#[cfg(target_arch = "x86_64")]
fn sse2(src: &[u8], size: Size) -> Vec<u8> {
    use std::arch::x86_64::*;
    let w = size.width as usize;
    let h = size.height as usize;
    let luma = w.checked_mul(h).unwrap();
    assert!(w.is_multiple_of(16) && h.is_multiple_of(2));
    assert_eq!(src.len(), luma.checked_mul(2).unwrap());
    let mut dst = vec![0u8; luma + luma / 2];
    let (y, uv) = dst.split_at_mut(luma);
    for row in (0..h).step_by(2) {
        for col in (0..w).step_by(16) {
            let pos = row * w + col;
            let chroma = row / 2 * w + col;
            // SAFETY: x64 は SSE2 必須。幅は 16 の倍数、高さは偶数で、上で全行の入力長を確認。
            // 2 行から各 32 バイトを非整列で読み、各行の Y に 16 バイト、UV に合計 16 バイト書く。
            unsafe {
                let upper = src.as_ptr().add(2 * pos);
                let lower = upper.add(2 * w);
                let a = _mm_loadu_si128(upper.cast());
                let b = _mm_loadu_si128(upper.add(16).cast());
                let c = _mm_loadu_si128(lower.cast());
                let d = _mm_loadu_si128(lower.add(16).cast());
                let mask = _mm_set1_epi16(255);
                let low = |x, y| _mm_packus_epi16(_mm_and_si128(x, mask), _mm_and_si128(y, mask));
                let high = |x, y| _mm_packus_epi16(_mm_srli_epi16::<8>(x), _mm_srli_epi16::<8>(y));
                _mm_storeu_si128(y.as_mut_ptr().add(pos).cast(), low(a, b));
                _mm_storeu_si128(y.as_mut_ptr().add(pos + w).cast(), low(c, d));
                let pairs = high(_mm_avg_epu8(a, c), _mm_avg_epu8(b, d));
                let u = uv.as_mut_ptr().add(chroma / 2);
                _mm_storel_epi64(u.cast(), low(pairs, pairs));
                _mm_storel_epi64(u.add(luma / 4).cast(), high(pairs, pairs));
            }
        }
    }
    dst
}

fn scalar(src: &[u8], size: Size) -> Vec<u8> {
    let w = size.width as usize;
    let luma = w * size.height as usize;
    let mut dst = vec![0; luma * 3 / 2];
    let (y, uv) = dst.split_at_mut(luma);
    // 4:2:2 の上下 2 行から色差を丸め平均する。輝度はそのまま残す。
    for (line, out) in src.chunks_exact(w * 2).zip(y.chunks_exact_mut(w)) {
        for (pixel, pair) in out.iter_mut().zip(line.as_chunks::<2>().0) {
            *pixel = pair[0];
        }
    }
    let avg = |a: u8, b: u8| (u16::from(a) + u16::from(b)).div_ceil(2) as u8;
    let (u, v) = uv.split_at_mut(luma / 4);
    for ((pair, u), v) in src
        .chunks_exact(w * 4)
        .zip(u.chunks_exact_mut(w / 2))
        .zip(v.chunks_exact_mut(w / 2))
    {
        let (top, bottom) = pair.split_at(w * 2);
        for (((u, v), a), b) in u
            .iter_mut()
            .zip(v)
            .zip(top.as_chunks::<4>().0)
            .zip(bottom.as_chunks::<4>().0)
        {
            *u = avg(a[1], b[1]);
            *v = avg(a[3], b[3]);
        }
    }
    dst
}

#[test]
#[ignore = "Windows の H.264 ハードウェアエンコーダーで 1080p60 を検証"]
fn reopen_hardware_encoder_with_cpu_i420() -> EncodeResult<()> {
    let mut config = Config::new(1920, 1080, FrameRate::new(60, 1)?);
    config.backend = Backend::Hardware;
    config.bitrate = Some(Rate::from_bps(16_000_000));
    config.color = Some(Color::BT709);
    let size = Size::new(1920, 1080);
    for _ in 0..2 {
        let mut mp4 = Mp4::new(60.)?;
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

#[test]
fn publish_once_and_skip_i420_without_subscribers() {
    let track = Arc::new(Track::new(1, 0));
    track.open(Format::Video {
        width: 4,
        height: 2,
        fps: 60.0,
    });
    let tap = Tap::open(&track, Pixel::Yuyv, convert::Color::default(), 4, 2).unwrap();
    let bgr = Bytes::from_static(&[17; 24]);
    assert_eq!(tap.publish(41, &[], bgr.clone()), Some(bgr.clone()));
    let mut rx = tap.tx.subscribe();
    let mut src = [1, 0, 2, 255, 3, 250, 4, 4, 5, 1, 6, 255, 7, 255, 8, 8];
    assert!(tap.publish(42, &src, bgr.clone()).is_none());
    src.fill(0);
    let (seq, still) = track.latest_video(0).unwrap();
    let raw = rx.try_recv().unwrap();
    assert_eq!((seq, still.at_us, still.bgr), (1, 42, bgr));
    assert_eq!(raw.at, 42);
    assert_eq!(&raw.data[..], &[1, 2, 3, 4, 5, 6, 7, 8, 1, 253, 255, 6]);
}

#[test]
fn optimized_paths_match_scalar_across_rows_and_chroma_planes() {
    for (width, height) in [(16, 2), (32, 6), (48, 8), (1920, 8)] {
        let size = Size::new(width, height);
        let src: Vec<u8> = (0..width * height * 2)
            .map(|i| (i.wrapping_mul(137) ^ (i / 23)) as u8)
            .collect();
        let expected = scalar(&src, size);
        let mut nv12 = expected[..(width * height) as usize].to_vec();
        let (u, v) = expected[nv12.len()..].split_at(nv12.len() / 4);
        for (&a, &b) in u.iter().zip(v) {
            nv12.extend([a, b]);
        }
        assert_eq!(yuyv420(&src, size), expected);
        assert_eq!(planar(&nv12, size), expected);
    }
}

#[test]
fn direct_paths_agree_on_luma_and_rounded_vertical_chroma() {
    let size = Size::new(4, 2);
    let packed = [1, 0, 2, 255, 3, 250, 4, 4, 5, 1, 6, 255, 7, 255, 8, 8];
    let nv12 = [1, 2, 3, 4, 5, 6, 7, 8, 1, 255, 253, 6];
    let i420 = planar(&nv12, size);
    assert_eq!(i420, [1, 2, 3, 4, 5, 6, 7, 8, 1, 253, 255, 6]);
    assert_eq!(yuyv420(&packed, size), i420);
}
