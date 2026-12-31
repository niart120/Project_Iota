//! Linux の単一プレーン V4L2 映像。列挙・取得ともデバイスと mmap は呼出側スレッドで解放する。
use super::{
    Device, Format, Sink, VideoMode,
    convert::{self, Color, Pixel as Input},
    modes::{NativeMode, Scan},
};
use linuxvideo::{
    BufType, CapabilityFlags as Caps, Device as Camera, Fract,
    format::{FrameIntervals, FrameSizes, PixFormat, PixelFormat as Pixel},
};
use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    time::Timespec,
};
use std::{fs, io};

// linuxvideo 0.3 の PixFormat には色属性の getter がないため、同じ fd の
// VIDIOC_G_FMT で確定値だけを読む。接続ごとに一度だけ実行する。
mod color {
    use super::Color;
    use rustix::ioctl::{self, Updater, opcode};
    use yuv::{YuvRange, YuvStandardMatrix};

    // videodev2.h: v4l2_format の union は 200 bytes、64 bit では 8 byte 境界。
    #[repr(C, align(8))]
    struct CaptureFormat {
        kind: u32,
        padding: u32,
        // v4l2_pix_format の width から flags まで。
        prefix: [u32; 9],
        ycbcr_enc: u32,
        quantization: u32,
        rest: [u32; 39],
    }
    const _: () = assert!(size_of::<CaptureFormat>() == 208);

    pub(super) fn read(capture: &linuxvideo::VideoCaptureDevice) -> Color {
        const G_FMT: ioctl::Opcode = opcode::read_write::<CaptureFormat>(b'V', 4);
        let mut fmt = CaptureFormat {
            kind: 1, // V4L2_BUF_TYPE_VIDEO_CAPTURE
            padding: 0,
            prefix: [0; 9],
            ycbcr_enc: 0,
            quantization: 0,
            rest: [0; 39],
        };
        // SAFETY: VIDEO_CAPTURE 用の初期化済み v4l2_format を渡す。
        // カーネルが書き込む全ビット列を受け入れ、ポインターを保持しない。
        if unsafe { ioctl::ioctl(capture, Updater::<G_FMT, _>::new(&mut fmt)) }.is_err() {
            return Color::default();
        }
        resolve(fmt.ycbcr_enc, fmt.quantization)
    }

    fn resolve(encoding: u32, quantization: u32) -> Color {
        let default = Color::default();
        Color {
            matrix: match encoding {
                1 | 3 | 5 => YuvStandardMatrix::Bt601, // 601, XV601, SYCC
                2 | 4 => YuvStandardMatrix::Bt709,     // 709, XV709
                6 => YuvStandardMatrix::Bt2020,
                8 => YuvStandardMatrix::Smpte240,
                _ => default.matrix,
            },
            range: match quantization {
                1 => YuvRange::Full,
                2 => YuvRange::Limited,
                _ => default.range,
            },
        }
    }

    #[test]
    fn missing_attributes_fall_back_independently() {
        assert_eq!(
            resolve(1, 0),
            Color {
                matrix: YuvStandardMatrix::Bt601,
                range: YuvRange::Limited
            }
        );
        assert_eq!(
            resolve(0, 1),
            Color {
                matrix: YuvStandardMatrix::Bt709,
                range: YuvRange::Full
            }
        );
        assert_eq!(resolve(0, 0), Color::default());
    }
}

const NV12: Pixel = Pixel::from_fourcc(*b"NV12");

pub(super) fn valid_device(device: &str) -> bool {
    device
        .strip_prefix("v4l2:/dev/video")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
}

fn supported(flags: Caps) -> bool {
    flags.contains(Caps::VIDEO_CAPTURE | Caps::STREAMING)
        && !flags.intersects(Caps::VIDEO_M2M | Caps::VIDEO_M2M_MPLANE)
}

fn camera(device: &str) -> io::Result<Camera> {
    if !valid_device(device) {
        return Err(invalid("V4L2 の識別子が不正です"));
    }
    let cam = Camera::open(&device[5..])?;
    if !supported(cam.capabilities()?.device_capabilities()) {
        return Err(invalid("映像取得に対応していないノードです"));
    }
    Ok(cam)
}

pub(super) fn list() -> Result<Vec<Device>, String> {
    let mut devices = Vec::new();
    for entry in fs::read_dir("/dev").map_err(|e| e.to_string())?.flatten() {
        let device = format!("v4l2:{}", entry.path().display());
        if !valid_device(&device) {
            continue;
        }
        if let Ok(caps) = Camera::open(entry.path()).and_then(|cam| cam.capabilities())
            && supported(caps.device_capabilities())
        {
            devices.push(Device {
                device,
                name: caps.card().to_owned(),
            });
        }
    }
    devices.sort_by(|a, b| a.device.cmp(&b.device));
    Ok(devices)
}

fn input(pixel: Pixel) -> Option<Input> {
    Some(match pixel {
        Pixel::YUYV => Input::Yuyv,
        NV12 => Input::Nv12,
        Pixel::MJPG | Pixel::JPEG => Input::Mjpeg,
        Pixel::RGB3 => Input::Rgb24,
        Pixel::BGR3 => Input::Bgr24,
        _ => return None,
    })
}

fn aligned(value: u32, min: u32, max: u32, step: u32) -> u32 {
    let step = step.max(1);
    min + (value.max(min).min(max).saturating_sub(min) / step) * step
}

// Fract の比較は u32 の最小公倍数を使う。指定値を含む積は u128 に広げる。
fn supported_interval(value: Fract, min: Fract, max: Fract, step: Option<Fract>) -> bool {
    let n = |f: Fract| u128::from(f.numerator());
    let d = |f: Fract| u128::from(f.denominator());
    if d(value) == 0 || d(min) == 0 || d(max) == 0 || n(value) * d(max) > n(max) * d(value) {
        return false;
    }
    let Some(delta) = (n(value) * d(min)).checked_sub(n(min) * d(value)) else {
        return false;
    };
    step.is_none_or(|s| {
        n(s) > 0 && d(s) > 0 && (delta * d(s)).is_multiple_of(d(min) * d(value) * n(s))
    })
}

// 連続範囲は両端と既定値に近い組を提示し、接続時に指定値も照合する。
fn candidates(cam: &Camera, filter: &VideoMode) -> io::Result<Vec<(NativeMode, Pixel)>> {
    let mut out = Vec::new();
    for format in cam.formats(BufType::VIDEO_CAPTURE) {
        let p = format?.pixel_format();
        let Some(label) = input(p).map(Input::name) else {
            continue;
        };
        if filter.format.as_deref().is_some_and(|v| v != label) {
            continue;
        }
        let sizes = match cam.frame_sizes(p) {
            Ok(FrameSizes::Discrete(v)) => v.into_iter().map(|s| (s.width(), s.height())).collect(),
            Ok(FrameSizes::Continuous(s) | FrameSizes::Stepwise(s)) => {
                let width = aligned(
                    filter.width.map_or(1920, |w| w.get()),
                    s.min_width(),
                    s.max_width(),
                    s.step_width(),
                );
                let height = aligned(
                    filter.height.map_or(1080, |h| h.get()),
                    s.min_height(),
                    s.max_height(),
                    s.step_height(),
                );
                vec![
                    (width, height),
                    (s.min_width(), s.min_height()),
                    (s.max_width(), s.max_height()),
                ]
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => continue,
            Err(e) => return Err(e),
        };
        for (width, height) in sizes {
            if width > 8192 || height > 8192 || width == 0 || height == 0 {
                continue;
            }
            let range = |min, max, step| {
                let mut intervals = vec![min, max];
                let target = filter.fps.map_or(Fract::new(1, 60), |r| {
                    Fract::new(r.denominator.get(), r.numerator.get())
                });
                if supported_interval(target, min, max, step) {
                    intervals.push(target)
                }
                intervals
            };
            let intervals = match cam.frame_intervals(p, width, height) {
                Ok(FrameIntervals::Discrete(v)) => v.into_iter().map(|i| *i.fract()).collect(),
                Ok(FrameIntervals::Stepwise(s)) => range(*s.min(), *s.max(), Some(*s.step())),
                Ok(FrameIntervals::Continuous(s)) => range(*s.min(), *s.max(), None),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => continue,
                Err(e) => return Err(e),
            };
            for interval in intervals {
                if let Some(mode) = NativeMode::new(
                    width,
                    height,
                    interval.denominator(),
                    interval.numerator(),
                    label.into(),
                ) && filter.matches(&mode)
                {
                    out.push((mode, p))
                }
            }
        }
    }
    out.sort_by_key(|(mode, _)| mode.rank());
    Ok(out)
}

pub(super) fn modes(device: &str) -> Scan {
    let cam = camera(device).map_err(|e| e.to_string())?;
    let list = candidates(&cam, &VideoMode::default()).map_err(|e| e.to_string())?;
    Ok(list.into_iter().map(|(m, _)| m).collect())
}

fn prepare(
    device: &str,
    mode: &NativeMode,
    pixel: Pixel,
) -> io::Result<(linuxvideo::stream::ReadStream, Input, u32, Color)> {
    let cam = camera(device)?;
    fcntl_setfl(&cam, fcntl_getfl(&cam)? | OFlags::NONBLOCK)?;
    let capture = cam.video_capture(PixFormat::new(mode.width, mode.height, pixel))?;
    let actual = capture.format();
    if actual.width() != mode.width
        || actual.height() != mode.height
        || actual.pixel_format() != pixel
    {
        return Err(invalid("V4L2 が異なる映像形式を選択しました"));
    }
    let stride = actual.bytes_per_line();
    let input = input(pixel).ok_or_else(|| invalid("未対応の映像形式です"))?;
    if let Some((row, _)) = input.plane_layout(mode.width, mode.height)
        && (stride as usize) < row
    {
        return Err(invalid("V4L2 の行間隔が不正です"));
    }
    let n = mode.fps.numerator.get();
    let d = mode.fps.denominator.get();
    let interval = capture.set_frame_interval(Fract::new(d, n))?;
    if interval.denominator() == 0
        || u64::from(interval.numerator()) * u64::from(n)
            != u64::from(interval.denominator()) * u64::from(d)
    {
        return Err(invalid("V4L2 が異なるフレームレートを選択しました"));
    }
    let color = if matches!(input, Input::Yuyv | Input::Nv12) {
        color::read(&capture)
    } else {
        Color::default()
    };
    Ok((capture.into_stream()?, input, stride, color))
}

fn capture(device: &str, sink: &Sink) -> io::Result<()> {
    let choices = candidates(&camera(device)?, &sink.mode)?;
    let mut last = invalid("条件に合う V4L2 形式がありません");
    for (mode, pixel) in choices {
        if sink.stopped() {
            return Ok(());
        }
        let (mut stream, pixel, stride, color) = match prepare(device, &mode, pixel) {
            Ok(stream) => stream,
            Err(e)
                if e.kind() == io::ErrorKind::InvalidInput
                    || e.kind() == io::ErrorKind::InvalidData
                    || e.kind() == io::ErrorKind::StorageFull =>
            {
                last = e;
                continue;
            }
            Err(e) => return Err(e),
        };
        let (width, height) = (mode.width, mode.height);
        sink.open(Format::Video {
            width,
            height,
            fps: mode.fps.value(),
        });
        let wait = Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        while !sink.stopped() {
            let mut fds = [PollFd::new(&stream, PollFlags::IN)];
            match poll(&mut fds, Some(&wait)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => (),
                Err(e) => return Err(e.into()),
            }
            let flags = fds[0].revents();
            if flags.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
                return Err(invalid("V4L2 映像の取得が中断されました"));
            }
            let result = stream.dequeue(|frame| {
                let at = crate::now();
                if frame.is_error() {
                    return Err(invalid("V4L2 が破損フレームを返しました"));
                }
                Ok((
                    at,
                    convert::decode(pixel, width, height, stride, &frame, color)?,
                ))
            });
            match result {
                Ok((at, data)) => sink.push(at, data.into()),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        return Ok(());
    }
    Err(last)
}

pub(super) fn run(device: &str, sink: &Sink) -> Result<(), String> {
    capture(device, sink).map_err(|e| e.to_string())
}

fn invalid(reason: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_respect_step_and_large_denominators() {
        let min = Fract::new(1, 120);
        let max = Fract::new(1, 1);
        assert!(supported_interval(Fract::new(1, 60), min, max, Some(min)));
        assert!(!supported_interval(
            Fract::new(1001, 60000),
            min,
            max,
            Some(min)
        ));
        assert!(supported_interval(Fract::new(1001, 60000), min, max, None));
        assert!(supported_interval(
            Fract::new(u32::MAX - 1, u32::MAX),
            min,
            max,
            None
        ));
    }

    #[test]
    fn nodes_and_capture_capabilities_are_required() {
        assert!(valid_device("v4l2:/dev/video14"));
        for bad in [
            "v4l2:/dev/video",
            "v4l2:/dev/video0/../video1",
            "camera:test",
            "v4l2:/tmp/video1",
        ] {
            assert!(!valid_device(bad));
        }
        let flags = Caps::VIDEO_CAPTURE | Caps::STREAMING;
        assert!(supported(flags));
        assert!(!supported(Caps::STREAMING));
        assert!(!supported(flags | Caps::VIDEO_M2M));
        assert!(input(Pixel::from_fourcc(*b"H264")).is_none());
    }
}
