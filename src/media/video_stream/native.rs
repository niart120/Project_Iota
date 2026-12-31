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
    scale_to_limited: bool,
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
        // HEVC MFT にはフルレンジ指定を無視して画素値だけをそのまま送るものがある。
        let scale_to_limited =
            color.range == YuvRange::Full && matches!(track.stream.codec, Codec::H265);
        if color.range == YuvRange::Full && !scale_to_limited {
            space.range = moq_video::color::Range::Full;
        }
        let (tx, _) = broadcast::channel(1);
        let feed = Feed {
            tx: tx.downgrade(),
            color: space,
            scale_to_limited,
            size: Size::new(width, height),
        };
        track.encoder.native.set(feed).ok()?;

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
        let mut data = Vec::from(raw.data);
        if self.scale_to_limited {
            let (y, uv) = data.split_at_mut((self.size.width * self.size.height) as usize);
            // Y は 16..235、U と V は 16..240 に丸める。中立色の 128 は維持する。
            for v in y {
                *v = 16 + ((u16::from(*v) * 219 + 127) / 255) as u8;
            }
            for v in uv {
                *v = 16 + ((u16::from(*v) * 224 + 127) / 255) as u8;
            }
        }
        let surface = Surface::I420(I420::new(self.size, data)?.with_color(self.color));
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
fn full_range_is_preserved_for_avc_and_scaled_for_hevc() {
    use moq_video::color::Range;
    for (codec, input, range, expected) in [
        (
            Codec::H264,
            YuvRange::Full,
            Range::Full,
            [0, 128, 255, 16, 0, 255],
        ),
        (
            Codec::H265,
            YuvRange::Full,
            Range::Limited,
            [16, 126, 235, 30, 16, 240],
        ),
        (
            Codec::H265,
            YuvRange::Limited,
            Range::Limited,
            [0, 128, 255, 16, 0, 255],
        ),
    ] {
        let mut track = Track::new(1, 0);
        track.stream.codec = codec;
        let track = Arc::new(track);
        let color = convert::Color {
            range: input,
            ..Default::default()
        };
        let tap = Tap::open(&track, Pixel::Nv12, color, 2, 2).unwrap();
        let feed = track.encoder.native.get().unwrap();
        let mut rx = tap.tx.subscribe();
        tap.publish(1, &[0, 128, 255, 16, 0, 255], Bytes::from_static(&[0; 12]));
        let frame = feed.prepare(rx.try_recv().unwrap()).unwrap();
        let Surface::I420(image) = frame.surface else {
            panic!()
        };
        assert_eq!(image.data(), expected);
        assert_eq!(image.color().unwrap().range, range);
        assert_eq!(feed.color.range, range);
    }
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
