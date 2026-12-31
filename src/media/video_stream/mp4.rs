use super::{Bytes, Codec, EncodeResult, Fragment, Timestamp};
use moq_mux::{
    codec::{h264, h265},
    container::{Frame as Sample, fmp4::Muxer},
};
use moq_net::Timescale;

// Annex B のパラメーターセットを初期化セグメントに移し、各 NAL を長さ付きに変換する。
enum SampleEntry {
    Avc(h264::Avc1),
    Hevc(h265::Hvc1),
}

pub(super) struct Mp4 {
    entry: SampleEntry,
    fps: f64,
    duration: Timestamp,
    mux: Option<(Muxer, Bytes)>,
}
impl Mp4 {
    pub(super) fn new(fps: f64, codec: Codec) -> EncodeResult<Self> {
        // 次の画像を待たず、表示時間だけを公称周期から µs 単位に丸める。
        Ok(Self {
            entry: match codec {
                Codec::H264 => SampleEntry::Avc(h264::Avc1::new()),
                Codec::H265 => SampleEntry::Hevc(h265::Hvc1::new()),
            },
            fps,
            duration: Timestamp::from_micros((1_000_000.0 / fps).round() as u64)?,
            mux: None,
        })
    }

    pub(super) fn started(&self) -> bool {
        self.mux.is_some()
    }

    pub(super) fn fragment(
        &mut self,
        sequence: u32,
        output: moq_video::encode::Encoded,
    ) -> EncodeResult<Fragment> {
        let payload = match &mut self.entry {
            SampleEntry::Avc(c) => c.transform(output.payload)?,
            SampleEntry::Hevc(c) => c.transform(output.payload)?,
        }
        .ok_or("映像サンプルなし")?;
        if self.mux.is_none() {
            let mut info = match &self.entry {
                SampleEntry::Avc(c) => h264::config(c.avcc().ok_or("avcC なし")?)?,
                SampleEntry::Hevc(c) => h265::config(c.hvcc().ok_or("hvcC なし")?)?,
            };
            info.framerate = Some(self.fps);
            let m = Muxer::video(&info)?.with_timescale(Timescale::MICRO)?;
            let init = m.init()?.ok_or("初期化セグメントなし")?;
            self.mux = Some((m, init));
        }
        let (m, init) = self.mux.as_ref().unwrap();
        let key = output.keyframe;
        let sample = Sample::new(output.timestamp, payload)
            .with_keyframe(key)
            .with_duration(self.duration);
        let bytes = m.fragment(sequence, &[sample], None)?;
        Ok(Fragment {
            init: init.clone(),
            key,
            bytes,
        })
    }
}
