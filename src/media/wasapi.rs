//! WASAPI 共有モードの録音エンドポイント。COM オブジェクトは呼出元スレッドに閉じ込める。
use super::{Device, Format, Pcm, SampleFormat, SampleRate, Sink, win};
use bytes::Bytes;
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{E_FAIL, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::{
            Audio::*,
            KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
            Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
        },
        System::{
            Com::{StructuredStorage::PropVariantToStringAlloc, *},
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::{Error, Owned, PWSTR, Result as WinResult},
};

pub(super) fn valid_device(device: &str) -> bool {
    device
        .strip_prefix("wasapi:")
        .is_some_and(|id| !id.is_empty() && !id.contains('\0'))
}

fn endpoints<T>(f: impl FnOnce(Vec<(String, IMMDevice)>) -> WinResult<T>) -> Result<T, String> {
    // SAFETY: このスレッドで取得した COM 参照を初期化の範囲内で解放する。
    win::with_mta("WASAPI", || unsafe {
        let service: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = service.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut all = Vec::new();
        for i in 0..devices.GetCount()? {
            let d = devices.Item(i)?;
            let id = take_string(d.GetId()?)?;
            all.push((format!("wasapi:{id}"), d));
        }
        f(all)
    })
}

/// 呼び出し側は CoTaskMemAlloc 由来の終端付き UTF-16 文字列の所有権を渡す。
unsafe fn take_string(s: PWSTR) -> WinResult<String> {
    // SAFETY: 呼出契約の通り。変換失敗時もメモリを返す。
    unsafe {
        scopeguard::defer! { CoTaskMemFree(Some(s.0.cast())) }
        s.to_string()
            .map_err(|_| Error::new(E_FAIL, "デバイス文字列を UTF-16 から変換できません"))
    }
}

fn friendly_name(device: &IMMDevice) -> WinResult<String> {
    // SAFETY: プロパティ値は変換後に一度だけ破棄。変換が確保した文字列は take_string が解放する。
    unsafe {
        // PROPVARIANT の Drop が PropVariantClear を呼ぶ。
        let value = device
            .OpenPropertyStore(STGM_READ)?
            .GetValue(&PKEY_Device_FriendlyName)?;
        take_string(PropVariantToStringAlloc(&value)?)
    }
}

pub(super) fn list() -> Result<Vec<Device>, String> {
    endpoints(|devices| {
        Ok(devices
            .into_iter()
            .map(|(device, d)| {
                let name = friendly_name(&d).unwrap_or_else(|_| device.clone());
                Device { device, name }
            })
            .collect())
    })
}

fn pcm(w: WAVEFORMATEX, tag: u32) -> WinResult<Pcm> {
    let channels = w.nChannels;
    let rate = w.nSamplesPerSec;
    let bits = w.wBitsPerSample;
    let sample = match (tag, bits) {
        (WAVE_FORMAT_PCM, 8) => SampleFormat::U8,
        (WAVE_FORMAT_PCM, 16) => SampleFormat::S16Le,
        (WAVE_FORMAT_PCM, 24) => SampleFormat::S24Le,
        (WAVE_FORMAT_PCM, 32) => SampleFormat::S32Le,
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleFormat::F32Le,
        (WAVE_FORMAT_IEEE_FLOAT, 64) => SampleFormat::F64Le,
        _ => {
            return Err(Error::new(
                E_FAIL,
                format!("未対応の PCM 形式です (tag={tag}, bits={bits})"),
            ));
        }
    };
    let pcm = Pcm {
        rate: SampleRate::Integer(rate),
        channels,
        sample,
    };
    if channels == 0 || rate == 0 || pcm.block_align() != usize::from(w.nBlockAlign) {
        return Err(Error::new(
            E_FAIL,
            "チャンネル数・サンプリング周波数・ブロック長のいずれかが無効です",
        ));
    }
    Ok(pcm)
}

fn initialize(client: &IAudioClient) -> WinResult<Pcm> {
    // SAFETY: GetMixFormat が返す拡張領域は cbSize の確認後のみ読む。Initialize 後は成功・失敗とも解放。
    unsafe {
        let p = client.GetMixFormat()?;
        scopeguard::defer! { CoTaskMemFree(Some(p.cast())) }
        let wave = *p;
        let mut tag = u32::from(wave.wFormatTag);
        if tag == WAVE_FORMAT_EXTENSIBLE {
            if usize::from(wave.cbSize)
                < size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()
            {
                return Err(Error::new(
                    E_FAIL,
                    "WAVEFORMATEXTENSIBLE のデータ長が不足しています",
                ));
            }
            let subtype = (*p.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
            tag = match subtype {
                KSDATAFORMAT_SUBTYPE_PCM => WAVE_FORMAT_PCM,
                KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => WAVE_FORMAT_IEEE_FLOAT,
                _ => {
                    return Err(Error::new(
                        E_FAIL,
                        format!("未対応の音声形式です: {subtype:?}"),
                    ));
                }
            };
        }
        let format = pcm(wave, tag)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            p,
            None,
        )?;
        Ok(format)
    }
}

fn packet(
    capture: &IAudioCaptureClient,
    align: usize,
    silence: u8,
) -> WinResult<Option<(i64, Bytes)>> {
    // SAFETY: 同じスレッド上で GetBuffer と ReleaseBuffer を対にする。
    unsafe {
        let (mut ptr, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
        capture.GetBuffer(&mut ptr, &mut frames, &mut flags, None, None)?;
        if frames == 0 {
            return Ok(None);
        }
        win::with_cleanup(
            "ReleaseBuffer",
            || capture.ReleaseBuffer(frames),
            || {
                let at = crate::now();
                let n = frames as usize * align;
                // SILENT は取得済みの無音区間。途絶時に別の区間を生成しない。
                let data = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    Bytes::from(vec![silence; n])
                } else if ptr.is_null() {
                    return Err(Error::new(E_FAIL, "音声バッファが空です"));
                } else {
                    Bytes::copy_from_slice(std::slice::from_raw_parts(ptr, n))
                };
                Ok(Some((at, data)))
            },
        )
    }
}

fn record(
    sink: &Sink,
    event: &Owned<HANDLE>,
    capture: &IAudioCaptureClient,
    align: usize,
    silence: u8,
) -> WinResult<()> {
    // SAFETY: 開始済みのクライアントに登録したイベント。取得スレッド内だけで待機する。
    unsafe {
        while !sink.stopped() {
            match WaitForSingleObject(**event, 20) {
                WAIT_TIMEOUT => continue,
                WAIT_OBJECT_0 => {}
                _ => return Err(Error::from_thread()),
            }
            while !sink.stopped() && capture.GetNextPacketSize()? > 0 {
                let Some((at, data)) = packet(capture, align, silence)? else {
                    break;
                };
                sink.push(at, data);
            }
        }
    }
    Ok(())
}

pub(super) fn run(device: &str, sink: &Sink) -> Result<(), String> {
    endpoints(|devices| {
        let (_, d) = devices
            .into_iter()
            .find(|(id, _)| id == device)
            .ok_or_else(|| Error::new(E_FAIL, format!("録音デバイスが見つかりません: {device}")))?;
        // SAFETY: イベントの所有者はこのスコープのみ。client と capture の解放まで閉じない。
        unsafe {
            let event = Owned::new(CreateEventW(None, false, false, None)?);
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            let format = initialize(&client)?;
            client.SetEventHandle(*event)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            win::with_cleanup(
                "IAudioClient::Stop",
                || client.Stop(),
                || {
                    sink.open(Format::Audio(format));
                    record(
                        sink,
                        &event,
                        &capture,
                        format.block_align(),
                        format.sample.silence(),
                    )
                },
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows::core::implement;

    #[implement(IAudioCaptureClient)]
    struct Packets {
        frames: u32,
        silent: bool,
        released: mpsc::Sender<(std::thread::ThreadId, u32)>,
    }

    impl IAudioCaptureClient_Impl for Packets_Impl {
        fn GetBuffer(
            &self,
            data: *mut *mut u8,
            frames: *mut u32,
            flags: *mut u32,
            _: *mut u64,
            _: *mut u64,
        ) -> WinResult<()> {
            // SAFETY: packet が渡す 3 つの出力先は呼び出し中有効。
            unsafe {
                *frames = self.frames;
                *flags = if self.silent {
                    AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                } else {
                    0
                };
                *data = std::ptr::null_mut();
            }
            Ok(())
        }
        fn ReleaseBuffer(&self, frames: u32) -> WinResult<()> {
            let _ = self.released.send((std::thread::current().id(), frames));
            if !self.silent {
                return Err(Error::from_hresult(AUDCLNT_E_DEVICE_INVALIDATED));
            }
            Ok(())
        }
        fn GetNextPacketSize(&self) -> WinResult<u32> {
            Ok(self.frames)
        }
    }

    #[test]
    fn packet_releases_nonempty_buffers_once_even_after_copy_failure() {
        win::with_mta("test", || {
            for (frames, silent) in [(0, true), (4, true), (4, false)] {
                let (released, rx) = mpsc::channel();
                let client: IAudioCaptureClient = Packets {
                    frames,
                    silent,
                    released,
                }
                .into();
                let result = packet(&client, 2, 128);
                if frames == 0 {
                    assert!(result?.is_none());
                } else {
                    assert_eq!(
                        rx.try_recv().unwrap(),
                        (std::thread::current().id(), frames)
                    );
                    if silent {
                        assert_eq!(result?.unwrap().1.as_ref(), &[128; 8]);
                    } else {
                        let err = result.unwrap_err();
                        assert_eq!(err.code(), E_FAIL);
                        assert!(err.message().contains("ReleaseBuffer"));
                    }
                }
                assert!(rx.try_recv().is_err());
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn mix_formats_preserve_wire_names_silence_and_whole_multichannel_frames() {
        for (tag, bits, name, silence) in [
            (WAVE_FORMAT_PCM, 8, "u8", 128),
            (WAVE_FORMAT_PCM, 16, "s16le", 0),
            (WAVE_FORMAT_PCM, 24, "s24le", 0),
            (WAVE_FORMAT_PCM, 32, "s32le", 0),
            (WAVE_FORMAT_IEEE_FLOAT, 32, "f32le", 0),
            (WAVE_FORMAT_IEEE_FLOAT, 64, "f64le", 0),
        ] {
            let align = 6 * bits / 8;
            let mut wave = WAVEFORMATEX {
                nChannels: 6,
                nSamplesPerSec: 48000,
                nBlockAlign: align,
                wBitsPerSample: bits,
                ..Default::default()
            };
            let format = pcm(wave, tag).unwrap();
            assert_eq!(format.sample.silence(), silence);
            let track = crate::media::Track::new(1, 50);
            track.open(Format::Audio(format));
            let info = serde_json::to_value(track.format().unwrap()).unwrap();
            assert_eq!(info["sample"], name);
            assert_eq!(info["channels"], 6);
            assert_eq!(info["rate"], 48000);
            let data = Bytes::from_iter(0..(3 * align) as u8);
            track.push(1, data.clone());
            assert_eq!(
                track.next(&mut 0).unwrap(),
                data.slice(usize::from(align)..)
            );
            wave.nBlockAlign += 1;
            assert!(pcm(wave, tag).is_err());
        }
    }

    #[test]
    fn invalid_mix_formats_are_rejected() {
        let mut wave = WAVEFORMATEX {
            nChannels: 2,
            nSamplesPerSec: 48000,
            nBlockAlign: 6,
            wBitsPerSample: 24,
            ..Default::default()
        };
        assert!(pcm(wave, WAVE_FORMAT_IEEE_FLOAT).is_err());
        wave.nSamplesPerSec = 0;
        assert!(pcm(wave, WAVE_FORMAT_PCM).is_err());
        wave.nSamplesPerSec = 48000;
        wave.nChannels = 0;
        wave.nBlockAlign = 0;
        assert!(pcm(wave, WAVE_FORMAT_PCM).is_err());
    }
    #[test]
    #[ignore = "Windows の録音エンドポイント列挙"]
    fn enumerate_recorders() {
        eprintln!("{:?}", list().unwrap());
    }
}
