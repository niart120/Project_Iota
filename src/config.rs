use serde::Deserialize;
use std::path::PathBuf;
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    pub input: Option<crate::input::Target>,
    pub video: Option<String>,
    pub video_stream: VideoStream,
    pub video_mode: Option<crate::media::VideoMode>,
    pub audio: Option<String>,
    pub mock_width: u32,
    pub mock_height: u32,
    pub mock_fps: u32,
    pub max_commands: usize,
    pub max_pending: usize,
    pub history: usize,
    pub wait_us: i64,
    pub timeout_us: i64,
    pub audio_buffer_us: i64,
    pub shutdown_us: i64,
    pub max_width: u32,
    pub max_height: u32,
    pub max_captures: usize,
    pub log: Settings,
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub path: PathBuf,
    #[serde(deserialize_with = "diagnostic_level")]
    pub level: crate::log::Level,
    pub access: bool,
    pub request: bool,
    pub execution: bool,
    pub observation: bool,
    pub images: bool,
    pub diagnostics_bytes: u64,
    pub access_bytes: u64,
    pub events_bytes: u64,
    pub files: usize,
    pub runs: usize,
}

// TOML では列挙型をテーブルでも表現できる。設定で許すのは文字列だけ。
fn diagnostic_level<'de, D: serde::Deserializer<'de>>(d: D) -> Result<crate::log::Level, D::Error> {
    use serde::de::{IntoDeserializer, value::Error};
    let name = String::deserialize(d)?;
    crate::log::Level::deserialize(name.into_deserializer())
        .map_err(|e: Error| serde::de::Error::custom(format_args!("log.level: {e}")))
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            path: "logs".into(),
            level: crate::log::Level::Info,
            access: false,
            request: false,
            execution: false,
            observation: false,
            images: false,
            diagnostics_bytes: 10 << 20,
            access_bytes: 10 << 20,
            events_bytes: 64 << 20,
            files: 10,
            runs: 10,
        }
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            port: 10740,
            input: None,
            video: None,
            video_mode: None,
            video_stream: VideoStream::default(),
            audio: None,
            mock_width: 1920,
            mock_height: 1080,
            mock_fps: 60,
            max_commands: 1024,
            max_pending: 16384,
            history: 10000,
            wait_us: 30_000_000,
            timeout_us: 5_000_000,
            audio_buffer_us: 500_000,
            shutdown_us: 10_000_000,
            max_width: 640,
            max_height: 480,
            max_captures: 32,
            log: Settings::default(),
        }
    }
}
impl Config {
    pub fn load(path: Option<PathBuf>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let mut c: Self = toml::from_str(
            &std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?,
        )
        .map_err(|e| e.to_string())?;
        macro_rules! check_range {
            ($($field:ident).+, $min:expr, $max:expr) => {
                if !($min..=$max).contains(&c.$($field).+) {
                    return Err(format!(
                        "{} = {}: {}～{} の範囲で指定してください",
                        stringify!($($field).+),
                        c.$($field).+,
                        $min,
                        $max
                    ));
                }
            };
        }
        macro_rules! check_min {
            ($($field:ident).+, $min:expr) => {
                if c.$($field).+ < $min {
                    return Err(format!(
                        "{} = {}: {} 以上で指定してください",
                        stringify!($($field).+),
                        c.$($field).+,
                        $min
                    ));
                }
            };
        }
        check_range!(video_stream.bitrate_bps, 1_000_000, 50_000_000);
        check_range!(port, 1, 65535);
        check_range!(mock_width, 16, 8192);
        check_range!(mock_height, 16, 8192);
        check_range!(mock_fps, 1, 240);
        check_range!(max_commands, 1, 1_000_000);
        check_range!(max_pending, 1, 10_000_000);
        check_range!(history, 1, 1_000_000);
        check_range!(wait_us, 0, 86_400_000_000i64);
        check_range!(timeout_us, 1, 86_400_000_000i64);
        check_range!(audio_buffer_us, 1, 60_000_000);
        check_range!(shutdown_us, 1, 86_400_000_000i64);
        check_range!(max_width, 1, u32::MAX);
        check_range!(max_height, 1, u32::MAX);
        check_range!(max_captures, 1, 1024);
        check_range!(log.files, 1, 100000);
        check_range!(log.runs, 0, 100000);
        check_min!(log.diagnostics_bytes, 1);
        check_min!(log.access_bytes, 1);
        check_min!(log.events_bytes, 1);
        if c.log.path.as_os_str().is_empty() {
            return Err("log.path に空文字は指定できません".into());
        }
        c.log.path = path.parent().unwrap().join(c.log.path);
        use crate::media::Kind;
        for (kind, source) in [(Kind::Video, &c.video), (Kind::Audio, &c.audio)] {
            if let Some(d) = source.as_deref()
                && !crate::media::valid_device(kind, d)
            {
                let kind = kind.name();
                return Err(format!(
                    "{kind} = {d:?}: mock または {kind}/list の device を指定してください"
                ));
            }
        }
        if c.video_mode.is_some() && !c.video.as_deref().is_some_and(crate::media::generic_video) {
            return Err("video_mode には汎用映像機器の video を指定してください".into());
        }
        Ok(c)
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", try_from = "String")]
#[schemars(inline)]
pub enum Codec {
    #[default]
    H264,
    H265,
}
impl TryFrom<String> for Codec {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "h264" => Ok(Self::H264),
            "h265" => Ok(Self::H265),
            _ => Err("video_stream.codec は h264 または h265 を指定してください"),
        }
    }
}
#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VideoStream {
    pub codec: Codec,
    #[schemars(range(min = 1000000, max = 50000000))]
    pub bitrate_bps: u32,
}
impl Default for VideoStream {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            bitrate_bps: 16_000_000,
        }
    }
}
