//! Media Foundation の非同期 Source Reader。未着のフレームを待たずに切断できる。
use super::convert::{self, Color, Pixel};
use super::video_stream::native::Tap;
use super::{Device, Format, Sink, VideoMode, modes::NativeMode, win};
use bytes::Bytes;
use std::{
    sync::{
        Mutex, OnceLock,
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};
use windows::{
    Win32::{Foundation::E_FAIL, Media::MediaFoundation::*, System::Com::*},
    core::{ComObject, Error, GUID, HRESULT, Interface, Ref, Result as WinResult, implement},
};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub(super) fn valid_device(device: &str) -> bool {
    device
        .strip_prefix("camera:")
        .is_some_and(|id| !id.is_empty() && !id.contains('\0'))
}

fn error(reason: impl AsRef<str>) -> Error {
    Error::new(E_FAIL, reason.as_ref())
}

fn attributes() -> WinResult<IMFAttributes> {
    let mut attrs = None;
    // SAFETY: 有効な出力先を渡して所有権を受け取る。
    unsafe {
        MFCreateAttributes(&mut attrs, 3)?;
    }
    attrs.ok_or_else(|| error("属性を作成できません"))
}

fn devices() -> WinResult<Vec<IMFActivate>> {
    let attrs = attributes()?;
    // SAFETY: 成功時、count 個の参照を各 1 回だけ Vec に移し、配列の領域だけを返す。
    unsafe {
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let (mut base, mut count) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&attrs, &mut base, &mut count)?;
        scopeguard::defer! { CoTaskMemFree(Some(base.cast())) }
        let devices = (0..count)
            .filter_map(|i| base.add(i as usize).read())
            .collect();
        Ok(devices)
    }
}

fn with_devices<T>(f: impl FnOnce(Vec<IMFActivate>) -> WinResult<T>) -> Result<T, String> {
    with_mf(|| devices().and_then(f))
}

fn with_mf<T>(f: impl FnOnce() -> WinResult<T>) -> Result<T, String> {
    win::with_mta("Media Foundation", || {
        // SAFETY: 列挙・取得専用のスレッド。MF のワークキューから呼ばない。
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            win::with_cleanup("MFShutdown", || MFShutdown(), f)
        }
    })
}

fn string(d: &IMFActivate, key: &GUID) -> WinResult<String> {
    // SAFETY: 終端を含めたサイズのバッファとその長さを渡す。
    unsafe {
        let len = d.GetStringLength(key)? as usize;
        let mut buf = vec![0; len + 1];
        d.GetString(key, &mut buf, None)?;
        String::from_utf16(&buf[..len])
            .map_err(|_| error("デバイス文字列を UTF-16 から変換できません"))
    }
}

fn id(d: &IMFActivate) -> WinResult<String> {
    Ok(format!(
        "camera:{}",
        string(d, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?
    ))
}

pub(super) fn list() -> Result<Vec<Device>, String> {
    with_devices(|all| {
        all.iter()
            .map(|d| {
                let device = id(d)?;
                let name = string(d, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                    .unwrap_or_else(|_| device.clone());
                Ok(Device { device, name })
            })
            .collect()
    })
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    pixel: Pixel,
    color: Color,
    width: u32,
    height: u32,
    fps: f64,
    stride: i32,
}

fn dimensions(t: &IMFMediaType) -> WinResult<(u32, u32, u32, u32)> {
    // SAFETY: 読み取り専用の属性値。上位・下位 32 ビット組の数値として読む。
    unsafe {
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE)?;
        let (w, h, n, d) = (
            (size >> 32) as u32,
            size as u32,
            (rate >> 32) as u32,
            rate as u32,
        );
        if w == 0
            || h == 0
            || n == 0
            || d == 0
            || w.checked_mul(h).and_then(|p| p.checked_mul(4)).is_none()
        {
            return Err(error("画像寸法またはフレームレートが無効です"));
        }
        Ok((w, h, n, d))
    }
}

#[allow(non_upper_case_globals)]
fn pixel(id: GUID) -> Option<Pixel> {
    match id {
        MFVideoFormat_YUY2 => Some(Pixel::Yuyv),
        MFVideoFormat_NV12 => Some(Pixel::Nv12),
        MFVideoFormat_MJPG => Some(Pixel::Mjpeg),
        // Media Foundation の RGB24 はメモリ上では B,G,R の順。
        MFVideoFormat_RGB24 => Some(Pixel::Bgr24),
        _ => None,
    }
}

#[allow(non_upper_case_globals)]
fn color(t: &IMFMediaType) -> Color {
    use yuv::{YuvRange, YuvStandardMatrix};
    let mut color = Color::default();
    // SAFETY: 確定した形式から独立した二つの整数属性を読み取る。
    unsafe {
        if let Ok(matrix) = t.GetUINT32(&MF_MT_YUV_MATRIX) {
            color.matrix = match MFVideoTransferMatrix(matrix as i32) {
                MFVideoTransferMatrix_BT601 => YuvStandardMatrix::Bt601,
                MFVideoTransferMatrix_BT709 => YuvStandardMatrix::Bt709,
                MFVideoTransferMatrix_SMPTE240M => YuvStandardMatrix::Smpte240,
                MFVideoTransferMatrix_BT2020_10 | MFVideoTransferMatrix_BT2020_12 => {
                    YuvStandardMatrix::Bt2020
                }
                _ => color.matrix,
            };
        }
        if t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok() == Some(MFNominalRange_0_255.0 as u32) {
            color.range = YuvRange::Full;
        }
    }
    color
}

fn layout(reader: &IMFSourceReader) -> WinResult<Layout> {
    // SAFETY: Reader が確定した形式から属性を取得する。
    unsafe {
        let current = reader.GetCurrentMediaType(VIDEO)?;
        let id = current.GetGUID(&MF_MT_SUBTYPE)?;
        let pixel = pixel(id).ok_or_else(|| error("未対応の映像形式です"))?;
        let (width, height, n, d) = dimensions(&current)?;
        let stride = if pixel == Pixel::Mjpeg {
            0
        } else {
            match current.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                Ok(v) => v as i32,
                Err(_) => MFGetStrideForBitmapInfoHeader(id.data1, width)?,
            }
        };
        if let Some((row, _)) = pixel.plane_layout(width, height)
            && ((stride.unsigned_abs() as usize) < row || (stride < 0 && pixel != Pixel::Bgr24))
        {
            return Err(error("MF の行間隔が不正です"));
        }
        let color = if matches!(pixel, Pixel::Yuyv | Pixel::Nv12) {
            color(&current)
        } else {
            Color::default()
        };
        Ok(Layout {
            pixel,
            color,
            width,
            height,
            fps: f64::from(n) / f64::from(d),
            stride,
        })
    }
}

fn native_types(reader: &IMFSourceReader) -> WinResult<Vec<(NativeMode, IMFMediaType)>> {
    let mut candidates = Vec::new();
    // SAFETY: reader が返すネイティブ型から属性を読み取る。ストリームの設定は変更しない。
    unsafe {
        for i in 0.. {
            let t = match reader.GetNativeMediaType(VIDEO, i) {
                Ok(t) => t,
                Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
                Err(e) => return Err(e),
            };
            if let Ok((w, h, n, d)) = dimensions(&t)
                && let Ok(id) = t.GetGUID(&MF_MT_SUBTYPE)
                && let Some(input) = pixel(id)
                && let Some(mode) = NativeMode::new(w, h, n, d, input.name().into())
            {
                candidates.push((mode, t));
            }
        }
    }
    Ok(candidates)
}

pub(super) fn modes(device: &str) -> super::modes::Scan {
    with_devices(|all| {
        let d = all
            .iter()
            .find(|d| id(d).is_ok_and(|v| v == device))
            .ok_or_else(|| error("映像デバイスが見つかりません"))?;
        // SAFETY: 列挙専用の同期 reader を破棄してから同じスレッドで機器を解放する。
        unsafe {
            let source: IMFMediaSource = d.ActivateObject()?;
            win::with_cleanup(
                "IMFActivate::ShutdownObject",
                || d.ShutdownObject(),
                || {
                    let attrs = attributes()?;
                    attrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
                    let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs)?;
                    Ok(native_types(&reader)?
                        .into_iter()
                        .map(|(mode, _)| mode)
                        .collect())
                },
            )
        }
    })
}

fn configure(reader: &IMFSourceReader, filter: &VideoMode) -> WinResult<Layout> {
    let ex: IMFSourceReaderEx = reader.cast()?;
    let mut candidates = native_types(reader)?;
    candidates.retain(|(mode, _)| filter.matches(mode));
    candidates.sort_by_key(|(mode, _)| mode.rank());
    // SAFETY: この reader から列挙したネイティブ形式を同じ映像ストリームに設定する。
    unsafe {
        let mut failure = error("映像の取得形式が見つかりません");
        for (mode, native) in candidates {
            let result = ex
                .SetNativeMediaType(VIDEO, &native)
                .and_then(|_| reader.SetCurrentMediaType(VIDEO, None, &native))
                .and_then(|_| layout(reader));
            match result {
                Ok(shape)
                    if shape.pixel.name() == mode.format
                        && shape.width == mode.width
                        && shape.height == mode.height
                        && shape.fps == mode.fps.value() =>
                {
                    return Ok(shape);
                }
                Ok(_) => failure = error("MF が異なる映像形式を選択しました"),
                Err(e) => failure = e,
            }
        }
        Err(failure)
    }
}

/// base は len バイトのロック範囲。行末の余白は未初期化の場合がある。
unsafe fn pack_locked(
    base: *const u8,
    len: usize,
    start: usize,
    pitch: i32,
    shape: Layout,
    native: Option<(&Tap, i64)>,
) -> WinResult<Option<Bytes>> {
    let Layout {
        pixel,
        width,
        height,
        color,
        ..
    } = shape;
    let decode = |src: &[u8], stride| {
        let bgr = convert::decode(pixel, width, height, stride, src, color)
            .map(Bytes::from)
            .map_err(|e| error(e.to_string()))?;
        Ok(match native {
            Some((tap, at)) => tap.publish(at, src, bgr),
            None => Some(bgr),
        })
    };
    let Some((row, rows)) = pixel.plane_layout(width, height) else {
        // SAFETY: 圧縮バッファの現在長だけを参照する。
        return decode(unsafe { std::slice::from_raw_parts(base, len) }, 0);
    };
    let step = pitch.unsigned_abs() as usize;
    if step < row || len < row * rows || (pitch < 0 && pixel != Pixel::Bgr24) {
        return Err(error("映像バッファの長さまたは行間隔が不正です"));
    }
    if pitch > 0 && step == row && start <= len - row * rows {
        // SAFETY: 余白のない全行がロック範囲内にある。
        return decode(
            unsafe { std::slice::from_raw_parts(base.add(start), row * rows) },
            row as u32,
        );
    }
    let mut packed = Vec::with_capacity(row * rows);
    for y in 0..rows {
        let offset = start
            .checked_add_signed(y as isize * pitch as isize)
            .filter(|&p| p <= len - row)
            .ok_or_else(|| error("映像の行位置が不正です"))?;
        // SAFETY: 検査した行の画素部分だけを読み、余白には触れない。
        packed.extend_from_slice(unsafe { std::slice::from_raw_parts(base.add(offset), row) });
    }
    if pixel == Pixel::Bgr24 {
        Ok(Some(packed.into()))
    } else {
        decode(&packed, row as u32)
    }
}

fn copy(
    sample: &IMFSample,
    shape: Layout,
    native: Option<(&Tap, i64)>,
) -> WinResult<Option<Bytes>> {
    // SAFETY: 成功したロックに対して解除までの間だけ Windows の返す有効長で参照。
    // pack が失敗した場合も、対応する Unlock を実行してからエラーを返す。
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut base = std::ptr::null_mut();
        let mut len = 0;
        if shape.pixel != Pixel::Mjpeg
            && let Ok(surface) = buffer.cast::<IMF2DBuffer2>()
        {
            let mut top = std::ptr::null_mut();
            let mut pitch = 0;
            surface.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut top,
                &mut pitch,
                &mut base,
                &mut len,
            )?;
            win::with_cleanup(
                "Unlock2D",
                || surface.Unlock2D(),
                || {
                    if base.is_null() || top < base {
                        Err(error("2D バッファの先頭が不正です"))
                    } else {
                        pack_locked(
                            base,
                            len as usize,
                            top as usize - base as usize,
                            pitch,
                            shape,
                            native,
                        )
                    }
                },
            )
        } else {
            buffer.Lock(&mut base, None, Some(&mut len))?;
            win::with_cleanup(
                "Unlock",
                || buffer.Unlock(),
                || {
                    if base.is_null() {
                        Err(error("映像バッファが空です"))
                    } else {
                        let start = if shape.stride < 0 {
                            shape.stride.unsigned_abs() as usize * (shape.height - 1) as usize
                        } else {
                            0
                        };
                        pack_locked(base, len as usize, start, shape.stride, shape, native)
                    }
                },
            )
        }
    }
}

struct Read {
    changed: bool,
    at: i64,
    data: Option<Bytes>,
}

// 未完了の ReadSample は最大一件。停止が先なら標本には触れず終了時の状態だけを残す。
#[derive(Default)]
enum Phase {
    #[default]
    Pending,
    Reading,
    Stopping,
}

#[implement(IMFSourceReaderCallback)]
struct Callback {
    shape: OnceLock<Layout>,
    native: OnceLock<Tap>,
    tx: SyncSender<WinResult<Read>>,
    phase: Mutex<Phase>,
}

fn check_read(status: HRESULT, flags: u32) -> WinResult<()> {
    status.ok()?;
    if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
        return Err(error(format!("映像の取得が終了しました (flags={flags})")));
    }
    Ok(())
}

impl Callback {
    fn notify_read(&self, status: HRESULT, flags: u32, read: impl FnOnce() -> WinResult<Read>) {
        let stopping = {
            let mut phase = self.phase.lock().unwrap();
            match *phase {
                Phase::Pending => {
                    *phase = Phase::Reading;
                    false
                }
                Phase::Reading => return,
                Phase::Stopping => true,
            }
        };
        // パニックを COM ABI の外へ送らない。ロック解除は copy 内で先に行われる。
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if stopping
                && status == MF_E_OPERATION_CANCELLED
                && flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0
            {
                return Ok(None);
            }
            check_read(status, flags)?;
            if stopping { Ok(None) } else { read().map(Some) }
        }))
        .unwrap_or_else(|_| Err(error("映像コールバックが異常終了しました")));
        if let Some(frame) = result.transpose() {
            let _ = self.tx.try_send(frame);
        }
    }
}

impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> WinResult<()> {
        self.notify_read(status, flags, || {
            let at = crate::now();
            let changed = flags
                & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                    | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32
                != 0;
            let shape = *self
                .shape
                .get()
                .ok_or_else(|| error("映像形式が設定されていません"))?;
            // 変更通知と同時に届いた標本は形式を再確認するまで解釈しない。
            let data = if changed {
                None
            } else {
                sample
                    .as_ref()
                    .map(|s| copy(s, shape, self.native.get().map(|tap| (tap, at))))
                    .transpose()?
                    .flatten()
            };
            Ok(Read { changed, at, data })
        });
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> WinResult<()> {
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> WinResult<()> {
        Ok(())
    }
}

struct ReaderEvents {
    callback: ComObject<Callback>,
    rx: Receiver<WinResult<Read>>,
}

impl ReaderEvents {
    fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let callback = ComObject::new(Callback {
            shape: OnceLock::new(),
            native: OnceLock::new(),
            tx,
            phase: Mutex::default(),
        });
        Self { callback, rx }
    }

    fn stop_pending(&self) -> WinResult<()> {
        // Flush の直前にも致命的エラーが届き得る。停止後に Reader は呼ばない。
        {
            let mut phase = self.callback.phase.lock().unwrap();
            if !matches!(*phase, Phase::Reading) {
                *phase = Phase::Stopping;
                return Ok(());
            }
        }
        // 既に通知が始まった一件だけ、コピーと解除が済んでから Reader を解放する。
        // 明示切断とプロセス終了の期限は取得スレッドの外で管理する。
        self.rx
            .recv()
            .map_err(|_| error("映像コールバックが終了しました"))??;
        Ok(())
    }

    fn after_shutdown(self, timeout: Duration) -> WinResult<()> {
        // 最後の COM 参照が消えると送信側も消える。未着の標本自体は要求しない。
        // 解放に伴う遅いエラー通知も拾い、参照が残った場合だけ期限で打ち切る。
        drop(self.callback);
        let started = std::time::Instant::now();
        let mut result = Ok(());
        loop {
            match self
                .rx
                .recv_timeout(timeout.saturating_sub(started.elapsed()))
            {
                Ok(frame) => result = result.and(frame.map(|_| ())),
                Err(mpsc::RecvTimeoutError::Disconnected) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return win::finish(
                        "IMFSourceReaderCallback",
                        result,
                        Err(error("映像コールバックの解放待ちがタイムアウトしました")),
                    );
                }
            }
        }
    }
}

fn capture(source: &IMFMediaSource, sink: &Sink, events: &ReaderEvents) -> WinResult<()> {
    let attrs = attributes()?;
    let callback = events.callback.as_interface::<IMFSourceReaderCallback>();
    // SAFETY: コールバックは reader が COM 参照を保持。別スレッドに渡すのは所有済みデータのみ。
    unsafe {
        attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &*callback)?;
        attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
        // ActivateObject を呼んだ側が ShutdownObject で終了する。Reader には委ねない。
        attrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(source, &attrs)?;
        let info = configure(&reader, &sink.mode)?;
        let _ = events.callback.shape.set(info);
        if let Some(track) = sink.source.track(sink.kind)
            && let Some(tap) = Tap::open(&track, info.pixel, info.color, info.width, info.height)
        {
            let _ = events.callback.native.set(tap);
        }
        sink.open(Format::Video {
            width: info.width,
            height: info.height,
            fps: info.fps,
        });
        while !sink.stopped() {
            *events.callback.phase.lock().unwrap() = Phase::Pending;
            reader.ReadSample(VIDEO, 0, None, None, None, None)?;
            loop {
                match events.rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(frame) => {
                        let Read { changed, at, data } = frame?;
                        if sink.stopped() {
                            return Ok(());
                        }
                        if changed && layout(&reader)? != info {
                            return Err(error("映像形式が変更されました"));
                        }
                        if let Some(bgr) = data {
                            sink.push(at, bgr);
                        }
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if !sink.stopped() => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return events.stop_pending();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(error("映像コールバックが終了しました"));
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn run(device: &str, sink: &Sink, timeout: Duration) -> Result<(), String> {
    with_devices(|all| {
        let d = all
            .iter()
            .find(|d| id(d).is_ok_and(|v| v == device))
            .ok_or_else(|| error(format!("映像デバイスが見つかりません: {device}")))?;
        // SAFETY: このスレッドで対象機器を開き、reader の終了後に同じ機器を解放する。
        unsafe {
            let events = ReaderEvents::new();
            let source: IMFMediaSource = d.ActivateObject()?;
            let result = win::with_cleanup(
                "IMFActivate::ShutdownObject",
                || d.ShutdownObject(),
                || capture(&source, sink, &events),
            );
            drop(source);
            win::finish("OnReadSample", result, events.after_shutdown(timeout))
        }
    })
}

#[cfg(test)]
mod tests;
