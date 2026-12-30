//! ALSA の録音用ハードウェア PCM。プラグイン名や設定ファイルを機器指定に渡さない。
use super::{Device, Devices, Format, Pcm, SampleFormat, SampleRate, Sink};
use alsa::{
    Ctl,
    Direction::Capture,
    PCM,
    ValueOr::Nearest,
    card,
    ctl::PcmDeviceIter,
    pcm::{Access, Format as Sample, HwParams},
};
use std::io;

pub(super) fn valid_device(device: &str) -> bool {
    let Some((card, pcm)) = device
        .strip_prefix("alsa:hw:")
        .and_then(|v| v.split_once(','))
    else {
        return false;
    };
    [card, pcm].iter().all(|s| {
        s.parse::<u32>()
            .is_ok_and(|n| n <= i32::MAX as u32 && n.to_string() == *s)
    })
}

fn inputs(card: card::Card) -> alsa::Result<Vec<Device>> {
    let ctl = Ctl::from_card(&card, true)?;
    let info = ctl.card_info()?;
    let mut entries = vec![];
    for pcm in PcmDeviceIter::new(&ctl) {
        let id = pcm?;
        match ctl.pcm_info(id, 0, Capture) {
            Ok(source) => entries.push(Device {
                device: format!("alsa:hw:{},{id}", card.get_index()),
                name: format!("{} ({})", info.get_name()?, source.get_name()?),
            }),
            Err(e) if e.errno() == rustix::io::Errno::NOENT.raw_os_error() => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(entries)
}

pub(super) fn list(devices: &mut Devices) {
    for card in card::Iter::new() {
        let failed = card.is_err();
        devices.append("alsa", card.and_then(inputs).map_err(|e| e.to_string()));
        if failed {
            break;
        }
    }
}

const SAMPLES: [(Sample, SampleFormat); 6] = [
    (Sample::S16LE, SampleFormat::S16Le),
    (Sample::S243LE, SampleFormat::S24Le),
    (Sample::S32LE, SampleFormat::S32Le),
    (Sample::FloatLE, SampleFormat::F32Le),
    (Sample::Float64LE, SampleFormat::F64Le),
    (Sample::U8, SampleFormat::U8),
];

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn configure(pcm: &PCM) -> Result<(Pcm, usize)> {
    let hw = HwParams::any(pcm)?;
    hw.set_access(Access::RWInterleaved)?;
    hw.set_rate_resample(false)?;
    let (native, sample) = SAMPLES
        .into_iter()
        .find(|(f, _)| hw.test_format(*f).is_ok())
        .ok_or("対応する ALSA の PCM 形式がありません")?;
    hw.set_format(native)?;
    hw.set_channels_near(2)?;
    hw.set_rate_near(48000, Nearest)?;
    hw.set_period_time_near(10_000, Nearest)?;
    hw.set_buffer_time_near(80_000, Nearest)?;
    pcm.hw_params(&hw)?;
    let actual = pcm.hw_params_current()?;
    let rate = actual.get_rate()?;
    let channels = actual.get_channels()?.try_into()?;
    let period = usize::try_from(actual.get_period_size()?)?;
    if actual.get_format()? != native || rate == 0 || channels == 0 || period == 0 {
        return Err("ALSA の録音形式が不正です".into());
    }
    let format = Pcm {
        sample,
        rate: SampleRate::Integer(rate),
        channels,
    };
    let align = format.block_align();
    if pcm.frames_to_bytes(1) != align as isize {
        return Err("ALSA のフレーム幅が一致しません".into());
    }
    Ok((format, period.min(rate as usize) * align))
}

fn retry(err: &alsa::Error) -> bool {
    let code = rustix::io::Errno::from_raw_os_error(err.errno());
    matches!(code, rustix::io::Errno::AGAIN | rustix::io::Errno::INTR)
}

fn capture(pcm: &PCM, sink: &Sink) -> Result<()> {
    let (format, size) = configure(pcm)?;
    let mut buffer = vec![0u8; size];
    let io = pcm.io_bytes();
    pcm.start()?;
    sink.open(Format::Audio(format));
    while !sink.stopped() {
        match pcm.wait(Some(20)) {
            Ok(false) => continue,
            Err(e) if retry(&e) => continue,
            Err(e) => return Err(e.into()),
            Ok(true) => (),
        }
        match io.readi(&mut buffer) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(frames) => {
                let at = crate::now();
                let bytes = frames * format.block_align();
                sink.push(at, bytes::Bytes::copy_from_slice(&buffer[..bytes]))
            }
            Err(e) if retry(&e) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    pcm.drop()?;
    Ok(())
}

pub(super) fn run(device: &str, sink: &Sink) -> std::result::Result<(), String> {
    if !valid_device(device) {
        return Err("ALSA の識別子が不正です".into());
    }
    let pcm = PCM::new(&device[5..], Capture, true).map_err(|e| e.to_string())?;
    capture(&pcm, sink).map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{Kind, Track};
    use std::{
        sync::{Arc, Weak},
        time::{Duration, Instant},
    };

    #[test]
    fn only_numeric_hardware_pcm_is_accepted() {
        for id in ["alsa:hw:0,0", "alsa:hw:12,31"] {
            assert!(valid_device(id))
        }
        for id in [
            "alsa:null",
            "alsa:default",
            "alsa:hw:-1,0",
            "alsa:hw:1,0,1",
            "alsa:hw:01,2",
            "alsa:hw:0,0\n",
            "alsa:plughw:1,2",
            "alsa:hw:1,file:out",
        ] {
            assert!(!valid_device(id))
        }
    }

    #[test]
    fn capture_from_null_pcm_selects_preferred_format_and_stops() {
        let track = Arc::new(Track::new(1, 100_000));
        let sink = Sink::new("test", Kind::Audio, track.clone(), Weak::new());
        // ALSA 内蔵の null PCM はテストで直接渡す。公開経路では開かない。
        let worker = std::thread::spawn(move || {
            let pcm = PCM::new("null", Capture, true).unwrap();
            capture(&pcm, &sink).map_err(|e| e.to_string())
        });
        let start = Instant::now();
        let bytes = loop {
            if let Some(data) = track.next(&mut 0) {
                break data;
            }
            if worker.is_finished() || start.elapsed() > Duration::from_secs(3) {
                track.close(None);
                panic!("null PCM のデータが届きません: {:?}", worker.join())
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let status = serde_json::json!(track.status("test"));
        track.close(None);
        worker.join().unwrap().unwrap();
        assert!(!bytes.is_empty() && bytes.len().is_multiple_of(4));
        assert_eq!(status["format"]["rate"], 48000);
        assert_eq!(status["format"]["channels"], 2);
        assert_eq!(status["format"]["sample"], "s16le");
    }

    #[test]
    fn capture_errors_do_not_retry_disconnect_or_overrun() {
        for (errno, expected) in [
            (rustix::io::Errno::AGAIN, true),
            (rustix::io::Errno::INTR, true),
            (rustix::io::Errno::NODEV, false),
            (rustix::io::Errno::PIPE, false),
        ] {
            assert_eq!(
                retry(&alsa::Error::new("readi", errno.raw_os_error())),
                expected
            );
        }
    }
}
