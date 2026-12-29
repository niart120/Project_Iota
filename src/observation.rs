use super::*;
use media::{Frame, Image, ImageFormat};
use operations::Observe;
use std::sync::atomic::{AtomicU64, Ordering};
impl Server {
    pub async fn snapshot(&self, args: Observe, id: Option<u64>) -> Result<Observation> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Observe {
            max_width: w,
            max_height: h,
            after_us: after,
            wait_us,
        } = args;
        let wait = self.wait(wait_us.unwrap_or(self.c.wait_us))?;
        let at = now();
        // 待機時間だけを明示したときは、記録する要求時刻を画像の取得条件にも使う。
        let after = after.or(wait_us.is_some_and(|us| us > 0).then_some(at));
        let oid = NEXT.fetch_add(1, Ordering::Relaxed);
        let meta = Attempt {
            observation_id: oid,
            request_id: id.map(ids::request),
            requested_us: at,
        };
        let (generation, frame) = self
            .media
            .snapshot(after, wait)
            .await
            .inspect_err(|e| meta.failed(&self.log, e))?;
        Ok(Observation {
            generation,
            frame,
            meta,
            w,
            h,
            log: self.log.clone(),
        })
    }
}
struct Attempt {
    observation_id: u64,
    request_id: Option<String>,
    requested_us: i64,
}
impl Attempt {
    fn failed(&self, log: &Log, e: &Error) {
        log.observation_failed(
            self.observation_id,
            self.request_id.as_deref(),
            self.requested_us,
            e.code,
        )
    }
}
#[derive(Clone, serde::Serialize)]
pub struct Metadata {
    pub generation: String,
    pub observation_id: u64,
    pub request_id: Option<String>,
    pub requested_us: i64,
    pub at_us: i64,
    pub width: u32,
    pub height: u32,
}

// 取得した画像への参照を固定してから変換を非同期に開始する。
pub struct Observation {
    generation: u64,
    frame: Frame,
    meta: Attempt,
    w: Option<u32>,
    h: Option<u32>,
    log: Arc<Log>,
}
impl Observation {
    pub async fn render(self, format: ImageFormat) -> Result<(Image, Metadata)> {
        let Self {
            generation,
            frame,
            meta,
            w,
            h,
            log,
        } = self;
        let at_us = frame.at_us;
        let (image, width, height) = tokio::task::spawn_blocking(move || {
            let frame = frame.resize(w, h);
            let (width, height) = (frame.width, frame.height);
            frame.encode(format).map(|image| (image, width, height))
        })
        .await
        .map_err(|e| Error::internal(&log, "画像の変換処理で内部エラーが発生しました", e))
        .and_then(|r| r.map_err(|e| Error::internal(&log, "PNG への変換に失敗しました", e)))
        .inspect_err(|e| meta.failed(&log, e))?;
        let meta = Metadata {
            generation: ids::generation(generation),
            observation_id: meta.observation_id,
            request_id: meta.request_id,
            requested_us: meta.requested_us,
            at_us,
            width,
            height,
        };
        log.picture(&meta, &image);
        Ok((image, meta))
    }
}

#[tokio::test]
async fn png_failure_keeps_encoder_details_in_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = Config::default().log;
    settings.path = root.path().to_owned();
    let (log, writer) = Log::start(settings);
    let frame = Frame {
        width: 1,
        height: 1,
        at_us: 0,
        bgr: Default::default(),
    };
    let cause = frame
        .clone()
        .write_png(Vec::new(), png::Compression::Fast)
        .unwrap_err()
        .to_string();
    let observation = Observation {
        generation: 1,
        frame,
        log,
        w: None,
        h: None,
        meta: Attempt {
            observation_id: 1,
            request_id: None,
            requested_us: 0,
        },
    };
    let error = observation.render(ImageFormat::Png).await.err().unwrap();
    assert_eq!(error.code, Code::Internal);
    assert!(!error.problem()["detail"].as_str().unwrap().contains(&cause));
    log::finish(writer).await.unwrap();
    let diagnostics =
        std::fs::read_to_string(crate::tests::run_dir(&root).join("diagnostics.jsonl")).unwrap();
    assert!(diagnostics.contains(&cause));
}
