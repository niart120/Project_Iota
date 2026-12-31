mod protocol;

use super::*;
use futures_util::FutureExt;

#[test]
fn typed_formats_serialize_as_flat_objects() {
    use serde_json::{json, to_value};
    let status = to_value(video().status("camera:1")).unwrap();
    assert_eq!(status["device"], "camera:1");
    assert_eq!(status["status"], "connected");
    assert_eq!(status.get("error"), Some(&json!(null)));
    let format = &status["format"];
    assert_eq!(format["width"], 2);
    assert_eq!(format["height"], 1);
    assert_eq!(format["fps"], 60.0);
    assert_eq!(format["pixel_format"], "bgr24");
    assert_eq!(format["codec"], "h264");
    assert_eq!(format["bitrate_bps"], 16_000_000);
    assert_eq!(format["generation"], crate::ids::generation(42));
    let pcm = Track::new(43, 500_000);
    pcm.open(Format::Audio(Pcm {
        rate: SampleRate::Integer(48000),
        channels: 2,
        sample: SampleFormat::S16Le,
    }));
    let format = to_value(pcm.format().unwrap()).unwrap();
    assert_eq!(format["generation"], crate::ids::generation(43));
    assert_eq!(format["rate"], 48000);
    assert_eq!(format["channels"], 2);
    assert_eq!(format["sample"], "s16le");
    let ponkan = Track::new(44, 500_000);
    ponkan.open(ponkan::format(Kind::Audio));
    assert_eq!(
        to_value(ponkan.format().unwrap()).unwrap()["rate"],
        67_027_964.0 / 2048.0
    );
}

#[test]
fn fractional_rate_preserves_whole_stereo_frames() {
    // 3 秒では 32,728 Hz に丸めると 1 組足りない。
    let Format::Audio(pcm) = ponkan::format(Kind::Audio) else {
        unreachable!()
    };
    assert_eq!(pcm.capacity(3_000_000), 98_185 * 4);
    for (buffer_us, frames) in [(1, 1), (61, 1), (62, 2), (2_048, 67)] {
        let track = Track::new(1, buffer_us);
        track.open(ponkan::format(Kind::Audio));
        let data = Bytes::from_iter((0..=255).cycle().take(68 * 4));
        track.push(1, data.clone());
        assert_eq!(track.next(&mut 0).unwrap(), data.slice((68 - frames) * 4..));
    }
}

#[test]
fn partial_enumeration_retains_successful_devices_and_reports_failed_backend() {
    let mut result = Devices::default();
    result.append("wasapi", Err("test failure".into()));
    result.append(
        "ponkan",
        Ok(vec![Device {
            device: "ponkan:index:1".into(),
            name: "test".into(),
        }]),
    );
    let response = serde_json::to_value(&result).unwrap();
    assert_eq!(
        response["warnings"],
        serde_json::json!(["wasapi: test failure"])
    );
    assert_eq!(response["devices"][0]["device"], "ponkan:index:1");
}

fn video() -> Track {
    let track = Track::new(42, 500_000);
    track.open(Format::Video {
        width: 2,
        height: 1,
        fps: 60.0,
    });
    track
}

#[tokio::test]
async fn observation_is_strict_and_disconnect_discards_last_frame() {
    let track = video();
    assert_eq!(
        track.frame(None, 0).await.err().unwrap().code,
        crate::Code::NoFrame
    );
    track.push(5, Bytes::from_static(b"123456"));
    assert_eq!(
        track.frame(Some(5), 0).await.err().unwrap().code,
        crate::Code::FrameNotReady
    );
    assert_eq!(track.frame(Some(4), 0).await.ok().unwrap().at_us, 5);
    track.push(5, Bytes::from_static(b"abcdef"));
    assert_eq!(track.frame(None, 0).await.ok().unwrap().bgr, &b"abcdef"[..]);
    let wait = track.frame(Some(6), 1_000_000);
    tokio::pin!(wait);
    tokio::select! {
        biased;
        _ = &mut wait => panic!("wait returned before disconnect"),
        _ = std::future::ready(()) => {}
    }
    track.close(None);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), wait)
            .await
            .unwrap()
            .is_err()
    );
    assert!(track.frame(None, 0).await.is_err());
}

#[test]
fn video_skips_intermediate_frames_but_does_not_repeat() {
    let track = video();
    track.push(12, Bytes::from_static(b"123456"));
    track.push(18, Bytes::from_static(b"abcdef"));
    let (seq, frame) = track.latest_video(0).unwrap();
    assert_eq!(frame.bgr, Bytes::from_static(b"abcdef"));
    assert!(track.latest_video(seq).is_none());
}

#[test]
fn pcm_slow_reader_loses_oldest_whole_samples_only() {
    let track = Track::new(6, 3_000);
    track.open(Format::Audio(Pcm {
        rate: SampleRate::Integer(1000),
        channels: 1,
        sample: SampleFormat::S16Le,
    }));
    let (mut fast, mut slow) = (0, 0);
    track.push(1, Bytes::from_static(b"1122"));
    assert_eq!(track.next(&mut fast), Some(Bytes::from_static(b"1122")));
    track.push(2, Bytes::from_static(b"3344"));
    assert_eq!(track.next(&mut slow), Some(Bytes::from_static(b"22")));
    assert_eq!(track.next(&mut slow), track.next(&mut fast));
    assert_eq!(track.next(&mut slow), None);
    track.push(3, Bytes::from_static(b"55667788"));
    assert_eq!(track.next(&mut fast), Some(Bytes::from_static(b"667788")));
}

#[test]
fn aspect_ratio_and_minimum_size() {
    assert_eq!(fit(1920, 1080, Some(640), Some(480)), (640, 360));
    assert_eq!(fit(1920, 1080, Some(641), Some(360)), (640, 360));
    assert_eq!(fit(400, 480, Some(640), Some(480)), (400, 480));
    assert_eq!(fit(400, 480, None, Some(32)), (26, 32));
    assert_eq!(fit(1, 480, None, Some(1)), (1, 1));
}

#[tokio::test]
async fn shared_ponkan_keeps_other_track_and_replaces_only_the_closed_generation() {
    let v = Arc::new(Track::new(1, 500_000));
    let a = Arc::new(Track::new(2, 500_000));
    let worker = Sink::new(PONKAN, Kind::Video, v.clone(), Default::default());
    let source = worker.source.clone();
    source.attach(Kind::Audio, a.clone()).unwrap();
    source.open_ponkan();
    assert!(v.format().is_ok() && a.format().is_ok());
    assert!(v.watch_timeout(0, "timeout").await);
    assert_eq!(v.status("test").error.as_deref(), Some("timeout"));
    assert!(a.format().is_ok() && !source.stopped());
    let next = Arc::new(Track::new(3, 500_000));
    source.attach(Kind::Video, next.clone()).unwrap();
    assert!(matches!(
        next.format().unwrap(),
        StreamFormat::Video(Video { generation: 3, .. })
    ));
    let (media, writer) = test_media();
    worker.finish(&media, Err("USB".into()));
    drop(media);
    writer.join().unwrap();
    for t in [a, next] {
        assert!(t.closed());
        assert_eq!(t.status("test").error.as_deref(), Some("USB"));
    }
    assert_eq!(v.status("test").error.as_deref(), Some("timeout"));
    assert!(source.stopped());
}

#[test]
fn encoding_original_size_does_not_change_the_shared_video() {
    let frame = Frame {
        width: 2,
        height: 1,
        at_us: 7,
        bgr: Bytes::from(vec![5, 17, 251, 8, 13, 99]),
    };
    frame
        .clone()
        .resize(Some(3), None)
        .encode(ImageFormat::Png)
        .unwrap();
    assert_eq!(frame.bgr.as_ref(), &[5, 17, 251, 8, 13, 99]);
}

#[test]
fn png_propagates_final_flush_failure() {
    struct FailedFlush;
    impl std::io::Write for FailedFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("flush failed"))
        }
    }
    let frame = Frame {
        at_us: 1,
        width: 1,
        height: 1,
        bgr: Bytes::from_static(&[1, 2, 3]),
    };
    assert!(
        frame
            .write_png(FailedFlush, png::Compression::Fast)
            .is_err()
    );
}

#[test]
fn resize_keeps_capture_timestamp_and_selects_whole_pixels() {
    let pic = Frame {
        at_us: 123,
        width: 2,
        height: 1,
        bgr: Bytes::from_static(&[0, 10, 250, 1, 2, 3]),
    };
    let p = pic.resize(Some(1), None);
    assert_eq!(p.at_us, 123);
    assert_eq!((p.width, p.height), (1, 1));
    assert_eq!(p.bgr.as_ref(), &[0, 10, 250]);
}

#[tokio::test]
async fn snapshot_cannot_mix_generation_and_picture_across_reconnect() {
    let (media, writer) = test_media();
    let install = |track: Arc<Track>| {
        let worker = Sink::new("mock", Kind::Video, track.clone(), Default::default());
        media.slots.lock().unwrap().sessions[Kind::Video as usize] = Some(Session {
            source: worker.source.clone(),
            track,
            release_by: None,
        });
        worker
    };
    let first = Arc::new(video());
    let _first = install(first.clone());
    let mut pending = Box::pin(media.snapshot(Some(10), 1_000_000));
    tokio::select! {
        biased;
        _ = &mut pending => panic!("missing first frame"),
        _ = std::future::ready(()) => {}
    }
    first.push(11, Bytes::from_static(b"123456"));
    let second = Arc::new(Track::new(43, 500_000));
    second.open(Format::Video {
        width: 2,
        height: 1,
        fps: 60.0,
    });
    second.push(12, Bytes::from_static(b"abcdef"));
    let _second = install(second);
    let (generation, frame) = pending.await.unwrap();
    assert_eq!((generation, frame.at_us), (42, 11));
    let (generation, frame) = media.snapshot(None, 0).await.unwrap();
    assert_eq!((generation, frame.at_us), (43, 12));
    drop(media);
    writer.join().unwrap();
}

fn test_media() -> (Media, std::thread::JoinHandle<()>) {
    let (log, writer) = Log::start(crate::config::Settings {
        level: crate::log::Level::Off,
        path: "target/media-test-logs".into(),
        ..Default::default()
    });
    (
        Media::new(64, 48, 60, 5_000_000, 500_000, Default::default(), log),
        writer,
    )
}

#[tokio::test]
async fn shutdown_does_not_wait_for_a_blocked_os_listing() {
    let (log, writer) = Log::start(crate::config::Settings {
        level: crate::log::Level::Off,
        ..Default::default()
    });
    let (server, input_worker) = crate::server(crate::Config::default(), log);
    let (resume, wait) = std::sync::mpsc::channel();
    let (started, active) = tokio::sync::oneshot::channel();
    let mut listing = server
        .media
        .subscribe_listing(Kind::Video, move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            Devices {
                warnings: vec!["late failure".into()],
                ..Devices::default()
            }
        })
        .unwrap();
    active.await.unwrap();
    {
        let mut request = std::pin::pin!(server.devices(Kind::Video));
        assert!(futures_util::poll!(&mut request).is_pending());
        server.closing.cancel();
        let result = futures_util::poll!(&mut request);
        assert!(matches!(result, std::task::Poll::Ready(Err(_))));
    }
    input_worker.begin_shutdown().await.unwrap();
    server.media.shutdown_all().await.unwrap();
    drop(server);
    // OS の列挙が止まったままでも記録を回収できる。失敗時も列挙を解放する。
    let finished = tokio::time::timeout(Duration::from_secs(2), crate::log::finish(writer)).await;
    resume.send(()).unwrap();
    listing.changed().await.unwrap();
    finished.expect("listing retained log sender").unwrap();
    assert_eq!(
        listing.borrow().as_ref().unwrap().warnings,
        ["late failure"]
    );
}

#[tokio::test]
async fn shutdown_closes_both_tracks_before_waiting_for_either_source() {
    for shared in [false, true] {
        let (media, writer) = test_media();
        let id = if shared { PONKAN } else { "mock" };
        let (video, first) = reserve(&media, Kind::Video, id);
        let (audio, second) = reserve(&media, Kind::Audio, id);
        assert_eq!(second.is_none(), shared);
        {
            let mut shutdown = std::pin::pin!(media.shutdown_all());
            assert!(futures_util::poll!(&mut shutdown).is_pending());
            assert!(video.track.closed() && audio.track.closed());
            first.unwrap().finish(&media, Ok(()));
            if let Some(other) = second {
                assert!(futures_util::poll!(&mut shutdown).is_pending());
                other.finish(&media, Ok(()));
            }
            shutdown.await.unwrap();
        }
        drop(media);
        writer.join().unwrap();
    }
}

#[tokio::test]
async fn shutdown_interrupts_startup_but_waits_for_device_release() {
    let (media, writer) = test_media();
    let (session, worker) = reserve(&media, Kind::Video, "mock");
    {
        let mut startup = std::pin::pin!(session.track.ready("mock"));
        assert!(futures_util::poll!(&mut startup).is_pending());
        let mut shutdown = std::pin::pin!(media.shutdown_all());
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(matches!(
            futures_util::poll!(&mut startup),
            std::task::Poll::Ready(Err(_))
        ));
        assert!(media.connect(Kind::Audio, "mock".into()).await.is_err());
        worker.unwrap().finish(&media, Ok(()));
        shutdown.await.unwrap();
    }
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn pending_mode_scan_excludes_only_the_target_video() {
    let (media, writer) = test_media();
    let (scan, tx) = Listing::pending();
    media.slots.lock().unwrap().mode_scan = ("camera:busy".into(), scan);
    let try_reserve = |id| {
        media.slots.lock().unwrap().reserve(
            Kind::Video,
            id,
            media.buffer_us,
            Arc::downgrade(&media.log),
        )
    };
    assert_eq!(
        try_reserve("camera:busy").err().unwrap().code,
        crate::Code::DeviceReleasing
    );
    let (_, worker) = try_reserve("camera:other").unwrap();
    worker.unwrap().finish(&media, Ok(()));
    drop(tx);
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn disconnect_times_out_but_retains_ownership_until_worker_releases_device() {
    let (mut media, writer) = test_media();
    media.timeout_us = 1000;
    let (_, worker) = reserve(&media, Kind::Video, "camera:blocked");
    let err = tokio::time::timeout(Duration::from_secs(1), media.disconnect(Kind::Video))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.code, crate::Code::ReleaseTimeout);
    let status = media.status(Kind::Video);
    assert_eq!(status.status, MediaStatus::Releasing);
    assert!(status.error.is_some());
    assert!(media.connect(Kind::Video, "mock".into()).await.is_err());
    worker.unwrap().finish(&media, Ok(()));
    assert_eq!(media.status(Kind::Video).status, MediaStatus::Failed);
    assert_eq!(media.status(Kind::Video).error, status.error);
    media.disconnect(Kind::Video).await.unwrap();
    assert!(media.session(Kind::Video).is_none());
    drop(media);
    writer.join().unwrap();
}

const PONKAN: &str = "ponkan:index:7";

#[tokio::test]
async fn late_ponkan_startup_opens_only_tracks_still_waiting() {
    let (media, writer) = test_media();
    let (video, worker) = reserve(&media, Kind::Video, PONKAN);
    let (audio, other) = reserve(&media, Kind::Audio, PONKAN);
    assert!(other.is_none());
    // 音声の要求元は応答待ちをやめ、先に予約した映像だけが期限を迎える。
    assert!(audio.track.ready(PONKAN).now_or_never().is_none());
    assert!(video.track.watch_timeout(0, "timeout").await);

    video.source.open_ponkan();
    assert_eq!(media.status(Kind::Video).status, MediaStatus::Failed);
    assert!(video.track.format().is_err());
    assert_eq!(media.status(Kind::Audio).status, MediaStatus::Connected);
    let (next, other) = reserve(&media, Kind::Video, PONKAN);
    assert!(other.is_none());
    assert_ne!(video.track.generation, next.track.generation);
    assert!(next.track.format().is_ok());
    worker.unwrap().finish(&media, Ok(()));
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn failed_ponkan_startup_ends_both_waits_and_allows_explicit_reconnect() {
    let (media, writer) = test_media();
    let (video, worker) = reserve(&media, Kind::Video, PONKAN);
    let (audio, other) = reserve(&media, Kind::Audio, PONKAN);
    assert!(other.is_none());
    let mut waiting = [&video, &audio].map(|s| Box::pin(s.track.ready(PONKAN)));
    for call in &mut waiting {
        assert!(futures_util::poll!(call).is_pending());
    }
    worker.unwrap().finish(&media, Err("USB".into()));
    for (kind, call) in [Kind::Video, Kind::Audio].into_iter().zip(waiting) {
        let err = call.now_or_never().expect("接続失敗が未通知").unwrap_err();
        assert_eq!(err.code, crate::Code::DeviceError);
        assert_eq!(media.status(kind).status, MediaStatus::Failed);
    }
    let (next, worker) = reserve(&media, Kind::Audio, PONKAN);
    next.source.open_ponkan();
    assert_eq!(media.status(Kind::Audio).status, MediaStatus::Connected);
    assert_eq!(media.status(Kind::Video).status, MediaStatus::Failed);
    worker.unwrap().finish(&media, Ok(()));
    drop(media);
    writer.join().unwrap();
}

#[test]
fn ponkan_release_blocks_both_directions_until_completion() {
    for first in [Kind::Video, Kind::Audio] {
        let (media, writer) = test_media();
        let (session, worker) = reserve(&media, first, PONKAN);
        assert!(worker.is_some());
        session.track.close(None);
        for k in [first, first.other()] {
            let error = media
                .slots
                .lock()
                .unwrap()
                .reserve(k, PONKAN, 500_000, Default::default())
                .err()
                .expect("まだ解放中");
            assert_eq!(error.code, crate::Code::DeviceReleasing);
        }
        assert!(media.session(first.other()).is_none());
        worker.unwrap().finish(&media, Ok(()));
        let (next, worker) = reserve(&media, first.other(), PONKAN);
        drop(media);
        writer.join().unwrap();
        assert!(worker.is_some());
        assert!(!Arc::ptr_eq(&next.source, &session.source));
    }
}

#[test]
fn share_only_a_live_ponkan_with_the_same_identifier() {
    let mut slots = Slots::default();
    let (video, _worker) = slots
        .reserve(Kind::Video, PONKAN, 500_000, Default::default())
        .unwrap();
    let (audio, worker) = slots
        .reserve(Kind::Audio, PONKAN, 500_000, Default::default())
        .unwrap();
    assert!(worker.is_none() && Arc::ptr_eq(&audio.source, &video.source));
    video.track.close(None);
    let (next, worker) = slots
        .reserve(Kind::Video, PONKAN, 500_000, Default::default())
        .unwrap();
    assert!(worker.is_none() && Arc::ptr_eq(&next.source, &audio.source));
    assert_ne!(video.track.generation, next.track.generation);
}

#[test]
fn unrelated_devices_can_start_independently() {
    for (first, other) in [(PONKAN, "mock"), ("mock", PONKAN), ("mock", "mock")] {
        let mut slots = Slots::default();
        let (v, _worker) = slots
            .reserve(Kind::Video, first, 500_000, Default::default())
            .unwrap();
        let (a, worker) = slots
            .reserve(Kind::Audio, other, 500_000, Default::default())
            .unwrap();
        assert!(worker.is_some() && !Arc::ptr_eq(&a.source, &v.source));
    }
}

#[test]
fn ponkan_list_uses_reservation_until_physical_release() {
    let (media, writer) = test_media();
    let (video, worker) = reserve(&media, Kind::Video, PONKAN);
    let list = || ponkan::candidates(&media.slots, &media.ponkan_scan, || Err("probe".into()));
    assert_eq!(list().unwrap()[0].device, PONKAN);
    let (audio, _) = reserve(&media, Kind::Audio, PONKAN);
    video.track.close(None);
    assert_eq!(list().unwrap()[0].device, PONKAN);
    audio.track.close(None);
    assert!(list().unwrap().is_empty());
    worker.unwrap().finish(&media, Ok(()));
    assert_eq!(list().unwrap_err(), "probe");
    drop(media);
    writer.join().unwrap();
}

#[test]
fn second_ponkan_waits_for_last_track_and_physical_release() {
    for first in [Kind::Video, Kind::Audio] {
        let (media, writer) = test_media();
        let (v, worker) = reserve(&media, first, PONKAN);
        let other = "ponkan:index:8";
        let attempt = || {
            media
                .slots
                .lock()
                .unwrap()
                .reserve(first.other(), other, 500_000, Default::default())
        };
        assert_eq!(attempt().err().unwrap().code, crate::Code::AlreadyConnected);
        assert!(!v.track.closed());
        v.track.close(None);
        assert_eq!(attempt().err().unwrap().code, crate::Code::DeviceReleasing);
        worker.unwrap().finish(&media, Ok(()));
        assert!(attempt().unwrap().1.is_some());
        drop(media);
        writer.join().unwrap();
    }
}

fn reserve(media: &Media, k: Kind, id: &str) -> (Session, Option<Sink>) {
    media
        .slots
        .lock()
        .unwrap()
        .reserve(k, id, 500_000, Arc::downgrade(&media.log))
        .unwrap()
}

fn pending_video(media: &Media) -> Sink {
    let (s, worker) = reserve(media, Kind::Video, "mock");
    s.track.open(ponkan::format(Kind::Video));
    worker.unwrap()
}

#[tokio::test]
async fn status_distinguishes_opening_from_releasing_the_same_device() {
    use serde_json::json;

    let (media, writer) = test_media();
    for kind in [Kind::Video, Kind::Audio] {
        let status = || serde_json::to_value(media.status(kind)).unwrap();
        assert_eq!(status()["status"], "disconnected");
        let (session, worker) = reserve(&media, kind, "mock");
        assert_eq!(
            status(),
            json!({"status":"connecting","device":"mock","error":null,"format":null})
        );
        session.track.open(ponkan::format(kind));
        assert_eq!(status()["status"], "connected");
        let mut close = std::pin::pin!(media.disconnect(kind));
        assert!(futures_util::poll!(&mut close).is_pending());
        assert_eq!(
            status(),
            json!({"status":"releasing","device":"mock","error":null,"format":null})
        );
        worker.unwrap().finish(&media, Ok(()));
        close.await.unwrap();
        assert_eq!(status()["status"], "disconnected");
    }
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn cancelled_disconnect_still_clears_the_slot() {
    let (media, writer) = test_media();
    let source = pending_video(&media);
    let mut call = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut call).is_pending());
    drop(call);
    source.finish(&media, Ok(()));
    let status = media.status(Kind::Video);
    assert_eq!(status.status, MediaStatus::Disconnected);
    assert!(status.device.is_none() && status.error.is_none());
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn disconnect_waiters_share_worker_failure() {
    let (media, writer) = test_media();
    let source = pending_video(&media);
    let mut first = Box::pin(media.disconnect(Kind::Video));
    let mut second = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut first).is_pending());
    assert!(futures_util::poll!(&mut second).is_pending());
    source.finish(&media, Err("worker failed".into()));
    for call in [first, second] {
        assert_eq!(call.await.unwrap_err().code, crate::Code::DeviceError);
    }
    let status = media.status(Kind::Video);
    assert_eq!(status.status, MediaStatus::Failed);
    assert_eq!(status.error.as_deref(), Some("worker failed"));
    media.disconnect(Kind::Video).await.unwrap();
    assert!(media.session(Kind::Video).is_none());
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn old_disconnect_never_reports_or_clears_a_new_generation() {
    let (media, writer) = test_media();
    let source = pending_video(&media);
    let mut call = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut call).is_pending());
    source.finish(&media, Ok(()));
    let next = pending_video(&media);
    let old_status = call.await.unwrap();
    assert_eq!(old_status.status, MediaStatus::Disconnected);
    assert!(old_status.device.is_none());
    assert_eq!(media.status(Kind::Video).status, MediaStatus::Connected);
    next.finish(&media, Ok(()));
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn shared_disconnect_only_waits_for_the_last_track() {
    let (media, writer) = test_media();
    let (video, worker) = reserve(&media, Kind::Video, PONKAN);
    let (audio, _) = reserve(&media, Kind::Audio, PONKAN);
    video.source.open_ponkan();

    let mut v = Box::pin(media.disconnect(Kind::Video));
    assert!(matches!(
        futures_util::poll!(&mut v),
        std::task::Poll::Ready(Ok(_))
    ));
    drop(v);
    assert!(audio.track.format().is_ok());
    let (next, other) = reserve(&media, Kind::Video, PONKAN);
    assert!(other.is_none());
    assert_ne!(video.track.generation, next.track.generation);
    assert!(next.track.format().is_ok());

    let mut a = Box::pin(media.disconnect(Kind::Audio));
    let mut v = Box::pin(media.disconnect(Kind::Video));
    assert!(matches!(
        futures_util::poll!(&mut a),
        std::task::Poll::Ready(Ok(_))
    ));
    drop(a);
    assert!(futures_util::poll!(&mut v).is_pending());
    assert!(
        media
            .slots
            .lock()
            .unwrap()
            .reserve(Kind::Audio, PONKAN, 500_000, Default::default())
            .is_err()
    );
    worker.unwrap().finish(&media, Ok(()));
    assert_eq!(v.await.unwrap().status, MediaStatus::Disconnected);
    assert!(media.session(Kind::Video).is_none() && media.session(Kind::Audio).is_none());
    drop(media);
    writer.join().unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancelled_waiter_does_not_reset_the_deadline() {
    let (mut media, writer) = test_media();
    media.timeout_us = 10_000;
    let worker = pending_video(&media);
    let mut call = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut call).is_pending());
    drop(call);
    tokio::time::advance(Duration::from_millis(5)).await;
    assert!(media.status(Kind::Video).error.is_none());
    let mut slow = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut slow).is_pending());
    // 初回の期限 (10 ms) は過ぎ、再試行からの期限 (15 ms) には達していない。
    tokio::time::advance(Duration::from_millis(6)).await;
    let status = media.status(Kind::Video);
    assert!(status.error.is_some());
    let mut repeated = Box::pin(media.disconnect(Kind::Video));
    assert!(matches!(
        futures_util::poll!(&mut repeated),
        std::task::Poll::Ready(Err(Error {
            code: crate::Code::ReleaseTimeout,
            ..
        }))
    ));
    drop(repeated);
    worker.finish(&media, Ok(()));
    // 完了通知とタイマーが両方読める待ち手も同じ結果を得る。
    assert_eq!(slow.await.unwrap_err().code, crate::Code::ReleaseTimeout);
    assert_eq!(media.status(Kind::Video).error, status.error);
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn shutdown_and_disconnect_share_failure_and_wait_for_the_other_source() {
    let (media, writer) = test_media();
    let worker = pending_video(&media);
    let (_, other) = reserve(&media, Kind::Audio, "mock");
    let mut disconnect = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut disconnect).is_pending());
    let mut shutdown = Box::pin(media.shutdown_all());
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    assert!(media.disconnect(Kind::Video).await.is_err());
    worker.finish(&media, Err("failed".into()));
    assert_eq!(disconnect.await.unwrap_err().detail, "failed");
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    other.unwrap().finish(&media, Ok(()));
    assert_eq!(shutdown.await.unwrap_err().detail, "failed");
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn shutdown_ignores_an_already_reported_fault() {
    let (media, writer) = test_media();
    pending_video(&media).finish(&media, Err("earlier failure".into()));
    assert!(media.status(Kind::Video).error.is_some());
    media.shutdown_all().await.unwrap();
    drop(media);
    writer.join().unwrap();
}

#[tokio::test]
async fn lost_worker_notification_is_not_success() {
    let (media, writer) = test_media();
    let worker = pending_video(&media);
    let mut call = Box::pin(media.disconnect(Kind::Video));
    assert!(futures_util::poll!(&mut call).is_pending());
    drop(worker);
    assert_eq!(call.await.unwrap_err().code, crate::Code::DeviceError);
    assert!(media.shutdown_all().await.is_err());
    drop(media);
    writer.join().unwrap();
}
