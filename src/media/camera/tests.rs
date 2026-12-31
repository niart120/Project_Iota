use super::*;

#[test]
fn stop_preserves_a_read_failure_after_receive_timeout() {
    with_mf(|| {
        let events = ReaderEvents::new();
        assert!(matches!(
            events.rx.recv_timeout(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        std::thread::scope(|scope| {
            let callback = &events.callback;
            scope
                .spawn(move || {
                    win::with_mta("callback", || {
                        let cb = callback.as_interface::<IMFSourceReaderCallback>();
                        let flags = MF_SOURCE_READERF_ERROR.0 as u32;
                        // SAFETY: 同じテスト用 COM オブジェクトに別の MTA スレッドで標本なしの異常を通知。
                        unsafe { cb.OnReadSample(HRESULT(0), 0, flags, 0, None) }
                    })
                })
                .join()
                .unwrap()
                .unwrap();
        });
        assert_eq!(events.stop_pending().unwrap_err().code(), E_FAIL);
        events.after_shutdown(Duration::from_secs(5))
    })
    .unwrap();
}

#[test]
fn stop_waits_for_a_copy_and_preserves_its_failure() {
    let events = ReaderEvents::new();
    let (started, wait) = mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let cb = &events.callback;
        scope.spawn(move || {
            cb.notify_read(HRESULT(0), 0, || {
                started.send(()).unwrap();
                Err(Error::from_hresult(MF_E_INVALIDMEDIATYPE))
            });
        });
        wait.recv().unwrap();
        assert_eq!(
            events.stop_pending().unwrap_err().code(),
            MF_E_INVALIDMEDIATYPE
        );
    });
}

#[test]
fn stop_skips_late_copies_but_preserves_errors_through_shutdown() {
    let fatal = MF_SOURCE_READERF_ERROR.0 as u32;
    for (status, flags, expected) in [
        (HRESULT(0), 0, None),
        (MF_E_OPERATION_CANCELLED, 0, None),
        (HRESULT(0), fatal, Some(E_FAIL)),
        (
            MF_E_OPERATION_CANCELLED,
            fatal,
            Some(MF_E_OPERATION_CANCELLED),
        ),
        (MF_E_INVALIDMEDIATYPE, 0, Some(MF_E_INVALIDMEDIATYPE)),
    ] {
        let events = ReaderEvents::new();
        events.stop_pending().unwrap();
        let mut copied = false;
        events.callback.notify_read(status, flags, || {
            copied = true;
            Err(Error::from_hresult(E_FAIL))
        });
        assert!(!copied);
        assert_eq!(
            events
                .after_shutdown(Duration::ZERO)
                .err()
                .map(|e| e.code()),
            expected
        );
    }
}

#[test]
fn shutdown_waits_for_the_last_callback_reference_even_after_a_late_failure() {
    for failure in [false, true] {
        let events = ReaderEvents::new();
        events.stop_pending().unwrap();
        let held = events.callback.clone();
        if failure {
            held.notify_read(MF_E_INVALIDMEDIATYPE, 0, || unreachable!());
        }
        let err = events.after_shutdown(Duration::ZERO).unwrap_err();
        if failure {
            assert_eq!(err.code(), MF_E_INVALIDMEDIATYPE);
        }
        assert!(err.message().contains("タイムアウト"));
        drop(held);
    }
}

#[test]
fn cancellation_before_stop_is_an_error() {
    let events = ReaderEvents::new();
    events
        .callback
        .notify_read(MF_E_OPERATION_CANCELLED, 0, || unreachable!());
    assert_eq!(
        events.stop_pending().unwrap_err().code(),
        MF_E_OPERATION_CANCELLED
    );
}

#[test]
fn mf_memory_and_surface_can_be_read_again_after_bad_layout() {
    // SAFETY: カメラを開かず、MF が確保した 2×2 の RGB24 領域を全て初期化する。
    with_mf(|| unsafe {
        let shape = Layout {
            width: 2,
            height: 2,
            fps: 60.,
            pixel: Pixel::Bgr24,
            color: Color::default(),
            stride: 8,
        };
        for surface in [false, true] {
            let buffer = if surface {
                let buf = MFCreate2DMediaBuffer(2, 2, MFVideoFormat_RGB24.data1, false)?;
                buf.cast::<IMF2DBuffer2>()?.ContiguousCopyFrom(&[7; 16])?;
                buf
            } else {
                let buf = MFCreateMemoryBuffer(16)?;
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                p.write_bytes(7, 16);
                buf.Unlock()?;
                buf.SetCurrentLength(16)?;
                buf
            };
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            assert!(
                copy(
                    &sample,
                    Layout {
                        width: 4096,
                        ..shape
                    },
                    None
                )
                .is_err()
            );
            assert_eq!(copy(&sample, shape, None)?.unwrap().as_ref(), &[7; 12]);
            // Lock2DSize を保持したままでは通常の Lock は成功しない。
            let mut p = std::ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            buffer.Unlock()?;
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn bgr_preserves_colors_and_honors_signed_pitch() {
    fn pack(data: &[u8], start: usize, pitch: i32, shape: Layout) -> WinResult<Bytes> {
        // SAFETY: テスト入力は全バイト初期化済み。
        unsafe { pack_locked(data.as_ptr(), data.len(), start, pitch, shape, None) }
            .map(Option::unwrap)
    }
    let shape = Layout {
        width: 2,
        height: 2,
        fps: 60.,
        pixel: Pixel::Bgr24,
        color: Color::default(),
        stride: -12,
    };
    let data = [1, 2, 3, 4, 5, 6, 0, 0, 0, 0, 0, 0, 7, 8, 9, 10, 11, 12];
    assert_eq!(
        &pack(&data, 12, -12, shape).unwrap()[..],
        &[7, 8, 9, 10, 11, 12, 1, 2, 3, 4, 5, 6]
    );
    assert_eq!(
        &pack(&data, 0, 12, shape).unwrap()[..],
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
    );
    assert!(pack(&data, 0, -12, shape).is_err());
    assert!(pack(&data[..17], 0, 12, shape).is_err());
}
#[test]
#[ignore = "Windows の Media Foundation 列挙"]
fn enumerate_cameras() {
    eprintln!("{:?}", list().unwrap());
}

#[test]
fn release_async_reader_with_an_outstanding_request() {
    use windows::Win32::UI::Shell::SHCreateMemStream;

    // 無音の PCM WAV を入力に、ハードウェアに依存せず実際の非同期通知を確認する。
    let mut wav = b"RIFF\x24\x04\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\x04\0\0".to_vec();
    wav.resize(44 + 1024, 0);
    // SAFETY: COM と MF の有効期間内に、読み取り専用のメモリから Reader を作る。
    with_mf(|| unsafe {
        let memory = SHCreateMemStream(Some(&wav)).ok_or_else(|| error("IStream"))?;
        let stream = MFCreateMFByteStreamOnStream(&memory)?;
        let mut object = None;
        let mut kind = MF_OBJECT_INVALID;
        MFCreateSourceResolver()?.CreateObjectFromByteStream(
            &stream,
            windows::core::w!("sample.wav"),
            MF_RESOLUTION_MEDIASOURCE.0 as u32,
            None,
            &mut kind,
            &mut object,
        )?;
        let source: IMFMediaSource = object.unwrap().cast()?;
        let events = ReaderEvents::new();
        let attrs = attributes()?;
        let cb = events.callback.as_interface::<IMFSourceReaderCallback>();
        attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &*cb)?;
        attrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs)?;
        reader.ReadSample(
            MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
            0,
            None,
            None,
            None,
            None,
        )?;
        let stopped = events.stop_pending();
        drop(reader);
        source.Shutdown()?;
        drop(attrs);
        drop(source);
        // WAV の通知が停止に先行した場合は映像形式が未設定のためコピー前に失敗する。
        if matches!(*events.callback.phase.lock().unwrap(), Phase::Reading) {
            eprintln!("read first");
            assert_eq!(stopped.unwrap_err().code(), E_FAIL);
        } else {
            eprintln!("stop first");
            stopped?;
        }
        events.after_shutdown(Duration::from_secs(5))
    })
    .unwrap();
}

#[test]
fn unsupported_native_formats_are_not_advertised() {
    assert_eq!(pixel(MFVideoFormat_RGB24), Some(Pixel::Bgr24));
    assert_eq!(pixel(MFVideoFormat_RGB32), None);
    assert_eq!(pixel(MFVideoFormat_P010), None);
}

#[test]
fn mf_color_attributes_override_defaults_independently() {
    use yuv::{YuvRange, YuvStandardMatrix};
    // SAFETY: テスト用メディア型に数値属性を設定するだけで機器を開かない。
    with_mf(|| unsafe {
        let t = MFCreateMediaType()?;
        assert_eq!(color(&t), Color::default());
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
        assert_eq!(
            color(&t),
            Color {
                matrix: YuvStandardMatrix::Bt709,
                range: YuvRange::Full
            }
        );
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
        assert_eq!(
            color(&t),
            Color {
                matrix: YuvStandardMatrix::Bt601,
                range: YuvRange::Full
            }
        );
        t.DeleteItem(&MF_MT_VIDEO_NOMINAL_RANGE)?;
        assert_eq!(
            color(&t),
            Color {
                matrix: YuvStandardMatrix::Bt601,
                range: YuvRange::Limited
            }
        );
        Ok(())
    })
    .unwrap();
}
