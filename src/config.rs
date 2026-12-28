use serde::Deserialize;
use std::path::PathBuf;
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    pub input: Option<crate::input::Target>,
    pub video: Option<String>,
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
        macro_rules! check {
            ($($field:ident).+, $range:expr) => {
                if !($range).contains(&c.$($field).+) {
                    return Err(format!("{} = {}: expected {:?}", stringify!($($field).+), c.$($field).+, $range));
                }
            };
        }
        check!(port, 1..=65535);
        check!(mock_width, 16..=8192);
        check!(mock_height, 16..=8192);
        check!(mock_fps, 1..=240);
        check!(max_commands, 1..=1_000_000);
        check!(max_pending, 1..=10_000_000);
        check!(history, 1..=1_000_000);
        check!(wait_us, 0..=86_400_000_000i64);
        check!(timeout_us, 1..=86_400_000_000i64);
        check!(audio_buffer_us, 1..=60_000_000);
        check!(shutdown_us, 1..=86_400_000_000i64);
        check!(max_width, 1..=u32::MAX);
        check!(max_height, 1..=u32::MAX);
        check!(max_captures, 1..=1024);
        check!(log.files, 1..=100000);
        check!(log.runs, 0..=100000);
        check!(log.diagnostics_bytes, 1..);
        check!(log.access_bytes, 1..);
        check!(log.events_bytes, 1..);
        if c.log.path.as_os_str().is_empty() {
            return Err("log.path: empty path".into());
        }
        c.log.path = path.parent().unwrap().join(c.log.path);
        use crate::media::Kind;
        for (kind, source) in [(Kind::Video, &c.video), (Kind::Audio, &c.audio)] {
            if let Some(d) = source.as_deref()
                && !crate::media::valid_device(kind, d)
            {
                let kind = kind.name();
                return Err(format!(
                    "{kind} = {d:?}: expected mock or device from {kind}/list"
                ));
            }
        }
        Ok(c)
    }
}
