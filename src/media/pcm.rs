//! 取得元と配信バッファで共有する PCM の形式。容量はチャンネル一組単位で計算する。
use serde::{Serialize, Serializer};
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(super) enum SampleFormat {
    U8,
    S16Le,
    S24Le,
    S32Le,
    F32Le,
    F64Le,
}

impl SampleFormat {
    fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::S16Le => 2,
            Self::S24Le => 3,
            Self::S32Le | Self::F32Le => 4,
            Self::F64Le => 8,
        }
    }

    #[cfg(windows)]
    pub(super) fn silence(self) -> u8 {
        match self {
            Self::U8 => 128,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum SampleRate {
    Integer(u32),
    Fraction(u32, NonZeroU32),
}

impl Serialize for SampleRate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Integer(rate) => serializer.serialize_u32(rate),
            Self::Fraction(n, d) => serializer.serialize_f64(f64::from(n) / f64::from(d.get())),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, schemars::JsonSchema)]
pub(super) struct Pcm {
    #[schemars(with="f64",extend("exclusiveMinimum" = 0))]
    /// サンプリング周波数（Hz）。小数の場合がある。
    pub rate: SampleRate,
    #[schemars(range(min = 1,max=u16::MAX))]
    pub channels: u16,
    pub sample: SampleFormat,
}

impl Pcm {
    pub(super) fn block_align(self) -> usize {
        self.sample.bytes() * usize::from(self.channels)
    }

    pub(super) fn capacity(self, buffer_us: i64) -> usize {
        let (n, d) = match self.rate {
            SampleRate::Integer(rate) => (rate, 1),
            SampleRate::Fraction(n, d) => (n, d.get()),
        };
        let frames = i128::from(n) * i128::from(buffer_us) / (1_000_000 * i128::from(d));
        frames.max(1) as usize * self.block_align()
    }
}
