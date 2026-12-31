use super::*;
use crate::operations::no_null_default;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrameRate {
    pub numerator: NonZeroU32,
    pub denominator: NonZeroU32,
}

impl FrameRate {
    pub fn value(self) -> f64 {
        f64::from(self.numerator.get()) / f64::from(self.denominator.get())
    }
}

fn supplied<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoMode {
    #[serde(default, deserialize_with = "supplied")]
    #[schemars(with="NonZeroU32",transform=no_null_default)]
    pub width: Option<NonZeroU32>,
    #[serde(default, deserialize_with = "supplied")]
    #[schemars(with="NonZeroU32",transform=no_null_default)]
    pub height: Option<NonZeroU32>,
    #[serde(default, deserialize_with = "supplied")]
    #[schemars(with="FrameRate",transform=no_null_default)]
    pub fps: Option<FrameRate>,
    #[serde(default, deserialize_with = "supplied")]
    #[schemars(with="String",transform=no_null_default)]
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
pub struct NativeMode {
    pub width: u32,
    pub height: u32,
    pub fps: FrameRate,
    pub format: String,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct VideoModes {
    pub modes: Vec<NativeMode>,
}

impl NativeMode {
    pub fn new(width: u32, height: u32, n: u32, d: u32, format: String) -> Option<Self> {
        if width.checked_mul(height)?.checked_mul(4)? == 0 {
            return None;
        }
        Some(Self {
            width,
            height,
            fps: FrameRate {
                numerator: NonZeroU32::new(n)?,
                denominator: NonZeroU32::new(d)?,
            },
            format,
        })
    }

    pub fn rank(&self) -> (u32, u64, u8) {
        (
            self.width.abs_diff(1920) + self.height.abs_diff(1080),
            ((self.fps.value() - 60.).abs() * 1000.) as u64,
            match self.format.as_str() {
                "YUYV" => 0,
                "NV12" => 1,
                _ => 2,
            },
        )
    }
}

impl VideoMode {
    pub fn matches(&self, m: &NativeMode) -> bool {
        self.width.is_none_or(|w| w.get() == m.width)
            && self.height.is_none_or(|h| h.get() == m.height)
            && self.format.as_ref().is_none_or(|f| f == &m.format)
            && self.fps.is_none_or(|r| {
                let cross = |a: FrameRate, b: FrameRate| {
                    u64::from(a.numerator.get()) * u64::from(b.denominator.get())
                };
                cross(r, m.fps) == cross(m.fps, r)
            })
    }
}

pub(super) type Scan = std::result::Result<Vec<NativeMode>, String>;
pub(crate) fn generic(device: &str) -> bool {
    valid_device(Kind::Video, device) && device != "mock" && !ponkan::valid_device(device)
}

impl Media {
    pub async fn modes(&self, device: String) -> Result<VideoModes> {
        if !generic(&device) {
            return Err(
                crate::operations::invalid("汎用映像機器の device を指定してください")
                    .at("/device"),
            );
        }
        let rx = {
            let mut slots = self.slots.lock().unwrap();
            if slots.shutdown {
                return Err(Error::shutting_down());
            }
            if slots.sessions[Kind::Video as usize]
                .as_ref()
                .is_some_and(|s| s.source.device == device && !s.source.finished())
            {
                return Err(Error::new(
                    crate::Code::AlreadyConnected,
                    "形式を列挙する前に映像機器を切断してください",
                ));
            }
            let (target, scan) = &mut slots.mode_scan;
            if scan.running() && *target != device {
                return Err(releasing());
            }
            // 別機器に直前の結果を返さない。通知直後は送信側がまだ生きていることがある。
            if *target != device {
                *scan = Listing::default();
                target.clone_from(&device);
            }
            scan.subscribe(move || camera::modes(&device))
                .map_err(|e| {
                    Error::internal(&self.log, "映像形式の列挙を開始できませんでした", e)
                })?
        };
        let mut modes = crate::listing::wait(rx, self.timeout_us, &self.log)
            .await?
            .map_err(|e| Error::new(crate::Code::DeviceError, e))?;
        modes.sort_by_key(NativeMode::rank);
        let mut seen = std::collections::HashSet::new();
        modes.retain(|m| seen.insert(m.clone()));
        Ok(VideoModes { modes })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn partial_constraints_keep_exact_frame_rates_and_auto_order() {
        let mode =
            |width, height, n, d| NativeMode::new(width, height, n, d, "YUYV".into()).unwrap();
        let near = mode(1920, 1080, 60000, 1001);
        let exact = mode(1920, 1080, 60, 1);
        let small = mode(1280, 720, 60, 1);
        let filter: VideoMode =
            serde_json::from_value(json!({"fps":{"numerator":120000,"denominator":2002}})).unwrap();
        assert!(filter.matches(&near));
        assert!(!filter.matches(&exact));
        let mut modes = [small.clone(), near.clone(), exact.clone()];
        modes.sort_by_key(NativeMode::rank);
        assert_eq!(modes, [exact, near, small]);
        for (args, count) in [
            (json!({"width":1920}), 2),
            (json!({"format":"MJPEG"}), 0),
            (json!({"format":"YUYV","height":720}), 1),
        ] {
            let filter: VideoMode = serde_json::from_value(args).unwrap();
            assert_eq!(modes.iter().filter(|m| filter.matches(m)).count(), count);
        }
        for bad in [
            json!({"width":0}),
            json!({"fps":{"numerator":60,"denominator":0}}),
            json!({"height":null}),
            json!({"fps":59.94}),
            json!({"unknown":1}),
        ] {
            assert!(serde_json::from_value::<VideoMode>(bad).is_err());
        }
    }

    #[test]
    fn same_resolution_and_rate_prefer_yuyv_then_nv12() {
        let make = |format: &str| NativeMode::new(1920, 1080, 60, 1, format.into()).unwrap();
        let mut modes = [make("MJPEG"), make("NV12"), make("YUYV")];
        modes.sort_by_key(NativeMode::rank);
        assert_eq!(modes.map(|m| m.format), ["YUYV", "NV12", "MJPEG"]);
    }
}
