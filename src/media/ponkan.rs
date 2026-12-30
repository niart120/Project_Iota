use super::*;
use ponkan_device::{DeviceInfo, enumerate};

fn key(device: &DeviceInfo) -> String {
    let serial = device.serial().to_bytes();
    if serial.is_empty() {
        format!("ponkan:index:{}", device.index())
    } else {
        let hex: String = serial.iter().map(|b| format!("{b:02x}")).collect();
        format!("ponkan:serial:{hex}")
    }
}

pub(super) fn valid_device(device: &str) -> bool {
    device
        .strip_prefix("ponkan:index:")
        .is_some_and(|s| s.parse::<u32>().is_ok_and(|i| i.to_string() == s))
        || device.strip_prefix("ponkan:serial:").is_some_and(|s| {
            !s.is_empty()
                && s.len().is_multiple_of(2)
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}

pub(super) fn list() -> std::result::Result<Vec<Device>, String> {
    Ok(enumerate()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|d| Device {
            device: key(d),
            name: d.product().into(),
        })
        .collect())
}

pub(super) fn format(kind: Kind) -> Format {
    if kind == Kind::Video {
        Format::Video {
            width: 400,
            height: 480,
            fps: 60.0,
        }
    } else {
        let (n, d) = ponkan_device::AUDIO_RATE;
        Format::Audio(Pcm {
            rate: SampleRate::Fraction(n, d.try_into().expect("Ponkan AUDIO_RATE denominator")),
            channels: 2,
            sample: SampleFormat::S16Le,
        })
    }
}

fn recoverable(error: &ponkan_device::Error) -> bool {
    matches!(
        error,
        ponkan_device::Error::Packet(_) | ponkan_device::Error::WaitTimeout
    )
}

#[test]
fn startup_packet_does_not_end_capture() {
    use ponkan_device::{Error, PacketLengthError};
    assert!(recoverable(&Error::Packet(PacketLengthError { actual: 2 })));
    assert!(recoverable(&Error::WaitTimeout));
    assert!(!recoverable(&Error::Stopped));
}

pub(super) fn candidates(
    slots: &Mutex<Slots>,
    scan: &Mutex<()>,
    list: impl FnOnce() -> std::result::Result<Vec<Device>, String>,
) -> std::result::Result<Vec<Device>, String> {
    let _scan = scan.lock().unwrap();
    {
        let slots = slots.lock().unwrap();
        if slots.shutdown {
            return Ok(Vec::new());
        }
        if let Some(session) = slots
            .sessions
            .iter()
            .flatten()
            .find(|s| valid_device(&s.source.device) && !s.source.finished())
        {
            if session.source.releasing() {
                return Ok(Vec::new());
            }
            return Ok(vec![Device {
                device: session.source.device.clone(),
                name: "Ponkan".into(),
            }]);
        }
    }
    list()
}

pub(super) fn run(device: &str, sink: &Sink, scan: &Mutex<()>) -> std::result::Result<(), String> {
    // 予約後の一覧は Source を参照する。先行する列挙だけを待つ。
    let devices = {
        let _scan = scan.lock().unwrap();
        if sink.stopped() {
            return Ok(());
        }
        enumerate().map_err(|e| e.to_string())?
    };
    if sink.stopped() {
        return Ok(());
    }
    let mut matching = devices.iter().filter(|d| key(d) == device);
    let selected = matching
        .next()
        .ok_or_else(|| format!("指定された Ponkan が見つかりません: {device}"))?;
    if matching.next().is_some() {
        return Err(format!("Ponkan のシリアル番号が重複しています: {device}"));
    }
    let mut handle = selected.connect().map_err(|e| e.to_string())?;
    sink.source.open_ponkan();
    while !sink.stopped() {
        let frame = match handle.read() {
            Ok(frame) => frame,
            // 接続直後の短い転送はその回だけ捨てる。途絶時計は更新しない。
            Err(e) if recoverable(&e) => continue,
            Err(e) => return Err(e.to_string()),
        };
        let at = (frame.captured_at_100ns / 10) as i64;
        if let Some(audio) = sink.source.track(Kind::Audio)
            && !frame.pcm.is_empty()
        {
            let samples: Vec<u8> = frame
                .pcm
                .iter()
                .flatten()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            audio.push(at, samples.into());
        }
        if let Some(video) = sink.source.track(Kind::Video) {
            let mut image = frame.video.compose_both();
            swap_rb(&mut image);
            video.push(at, image.into());
        }
    }
    Ok(())
}
