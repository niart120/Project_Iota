use crate::ids;
use crate::{Config, Error, Result, Server, input, media, now};
use media::Kind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

// 省略可能と明示 null を区別する。None は利用者向け既定値ではない。
pub fn no_null_default(s: &mut schemars::Schema) {
    s.remove("default");
}

pub fn invalid(detail: impl ToString) -> Error {
    Error::new(crate::Code::InvalidArgument, detail)
}

// 単位列挙型へのオブジェクト表現を許さない。
pub fn string_enum<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<T, D::Error> {
    let name = String::deserialize(d)?;
    T::deserialize(serde::de::value::StringDeserializer::new(name))
}

pub fn args<T: DeserializeOwned>(v: Value) -> Result<T> {
    crate::error::object(&v, "")?;
    crate::error::decode(&v)
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputGuard {
    /// status の instance_id と一致する起動でのみ実行する。省略時は照合しない。
    #[schemars(default,with="String",length(min=1),transform=no_null_default)]
    instance_id: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoConnect {
    #[schemars(length(min = 1))]
    pub device: String,
    #[schemars(default,with="media::VideoMode",transform=no_null_default)]
    pub mode: Option<media::VideoMode>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Device")]
pub struct Connect {
    #[schemars(length(min = 1))]
    /// 機器一覧の取得結果に含まれる device 識別子をそのまま指定する。
    pub device: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputConnect {
    #[schemars(default,with="String",transform=no_null_default)]
    device: Option<String>,
    #[schemars(default,with="PortName",transform=no_null_default)]
    port: Option<String>,
    #[schemars(default,with="String",transform=no_null_default,extend("enum"=["ch552","pokecon","3ds"]))]
    protocol: Option<String>,
    #[schemars(default,with="u32",transform=no_null_default,extend("enum"=[9600,19200,38400,57600,115200]))]
    baud_rate: Option<u32>,
}
#[derive(JsonSchema)]
#[schemars(inline)]
#[allow(dead_code)]
// 一部の検証器で $ が末尾の改行の直前にも一致するため、文字種も検査する。
#[schemars(extend("not"={"pattern":r"[\x00-\x1f\x7f-\x9f\u2028\u2029]"}))]
/// Windows の COM1～COM65535 または Linux の USB シリアルポート。
pub(crate) struct PortName(
    #[schemars(regex(
        pattern = r"^(COM([1-9][0-9]{0,3}|[1-5][0-9]{4}|6[0-4][0-9]{3}|65[0-4][0-9]{2}|655[0-2][0-9]|6553[0-5])|/dev/tty(USB|ACM)[0-9]+|/dev/serial/by-(id|path)/([^./][^/]*|[.][^./][^/]*|[.][.][^/]+))$"
    ))]
    String,
);
#[derive(JsonSchema)]
#[schemars(tag = "protocol", rename_all = "lowercase", deny_unknown_fields)]
#[allow(dead_code)]
#[schemars(rename = "InputConnect")]
pub(crate) enum InputOptions {
    #[schemars(title = "Ch552Input")]
    Ch552 {
        port: PortName,
        #[schemars(with="u32",default,extend("enum"=input::Target::CH552_RATES,"default"=9600))]
        baud_rate: Option<u32>,
    },
    #[schemars(title = "PokeConInput")]
    PokeCon {
        port: PortName,
        #[schemars(with="u32",default,extend("enum"=input::Target::POKECON_RATES,"default"=9600))]
        baud_rate: Option<u32>,
    },
    #[schemars(rename = "3ds")]
    #[schemars(title = "ThreeDsInput")]
    ThreeDs {
        port: PortName,
        #[schemars(with="u32",default,extend("enum"=input::Target::THREE_DS_RATES,"default"=115200))]
        baud_rate: Option<u32>,
    },
    #[schemars(untagged)]
    #[schemars(title = "MockInput")]
    Mock {
        #[schemars(extend("const"="mock"))]
        device: String,
    },
}
impl InputConnect {
    fn target(self) -> Result<input::Target> {
        match (self.device, self.port, self.protocol, self.baud_rate) {
            (Some(d), None, None, None) if d == "mock" => Ok(input::Target::Mock),
            (None, Some(port), Some(protocol), rate) => {
                input::Target::serial(&protocol, port, rate)
            }
            _ => Err(invalid(
                "port と protocol、または device=mock を指定してください",
            )),
        }
    }
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    /// status の instance_id と一致する起動でのみ実行する。省略時は照合しない。
    #[schemars(default,with="String",length(min=1),transform=no_null_default)]
    instance_id: Option<String>,
    #[schemars(length(min = 1))]
    /// dispatch が返した request_id をそのまま渡す。サーバー再起動後は無効になる。
    pub request_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    /// status の instance_id と一致する起動でのみ実行する。省略時は照合しない。
    #[schemars(default,with="String",length(min=1),transform=no_null_default)]
    pub instance_id: Option<String>,
    #[schemars(length(min = 1))]
    /// dispatch が返した request_id をそのまま渡す。サーバー再起動後は無効になる。
    pub request_id: String,
    #[schemars(with="i64",default,extend("default"=0),range(min=0,max=i64::MAX))]
    /// 最大待機時間（マイクロ秒）。上限は status の limits.max_wait_us。省略時または 0 は待たずに現在の状態を返す。
    pub wait_us: Option<i64>,
}
#[derive(JsonSchema)]
#[schemars(inline)]
#[allow(dead_code)]
pub(crate) struct Dimension(#[schemars(range(min=1,max=u32::MAX))] u32);
#[derive(Deserialize, Default, Clone, Copy, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Observe {
    #[schemars(with="Dimension",default,transform=crate::operations::no_null_default)]
    /// この観測の上限幅（ピクセル）。省略した場合は元画像の幅を上限とする。指定された幅と高さの上限に収まるよう、縦横比を保って縮小し、拡大しない。
    pub max_width: Option<u32>,
    #[schemars(with="Dimension",default,transform=crate::operations::no_null_default)]
    /// この観測の上限高さ（ピクセル）。省略した場合は元画像の高さを上限とする。指定された幅と高さの上限に収まるよう、縦横比を保って縮小し、拡大しない。
    pub max_height: Option<u32>,
    #[schemars(with="i64",default,transform=crate::operations::no_null_default,range(min=0,max=i64::MAX))]
    /// 取得時刻がこのサーバー時刻（マイクロ秒）を厳密に超える画像を待つ。
    pub after_us: Option<i64>,
    #[schemars(with="i64",default,transform=crate::operations::no_null_default,range(min=0,max=i64::MAX))]
    /// 最大待機時間（マイクロ秒）。上限は limits.max_wait_us。0 は待たずに判定する。after_us を省略して 1 以上を指定すると要求時刻より後の画像を待つ。after_us 指定時に省略すると limits.max_wait_us を使う。
    pub wait_us: Option<i64>,
}
impl Observe {
    pub fn checked(self) -> Result<Self> {
        if self.max_width == Some(0) {
            return Err(invalid("max_width は 1 以上で指定してください").at("/max_width"));
        }
        if self.max_height == Some(0) {
            return Err(invalid("max_height は 1 以上で指定してください").at("/max_height"));
        }
        if self.after_us.is_some_and(|n| n < 0) {
            return Err(invalid("after_us は 0 以上で指定してください").at("/after_us"));
        }
        Ok(self)
    }
    pub fn for_mcp(mut self, c: &Config) -> Result<Self> {
        self.max_width.get_or_insert(c.max_width);
        self.max_height.get_or_insert(c.max_height);
        self.checked()
    }
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Clock {
    #[schemars(extend("enum" = ["QPC", "CLOCK_MONOTONIC"]))]
    /// Windows は QPC、Linux は CLOCK_MONOTONIC。
    clock: &'static str,
    #[schemars(range(min=0,max=i64::MAX))]
    /// この PC の単調増加時計の現在値（マイクロ秒）。
    now_us: i64,
}
pub fn clock() -> Clock {
    Clock {
        clock: crate::clock::NAME,
        now_us: now(),
    }
}
#[derive(Serialize, schemars::JsonSchema)]
struct Limits {
    #[schemars(range(min = 1))]
    /// 1 回の要求で指定できる展開後の基本命令数の上限。設定の max_commands と max_pending の小さい方。
    max_commands: usize,
    #[schemars(range(min = 1))]
    /// サーバー全体で保持できる未送信の基本命令数の上限。
    max_pending_commands: usize,
    #[schemars(range(min=0,max=i64::MAX))]
    /// 静止画観測および非同期結果照会の待機上限（マイクロ秒）。
    max_wait_us: i64,
    #[schemars(range(min = 1))]
    /// MCP 同期操作での最終画像を含む撮影枠数の上限。
    max_captures: usize,
    #[schemars(range(min = 1))]
    /// 完了した非同期要求の結果を保持する件数。
    history: usize,
}
#[derive(Serialize, schemars::JsonSchema)]
struct McpDefaults {
    #[schemars(range(min = 1,max=u32::MAX))]
    /// MCP 画像取得で max_width を省略したときに適用する上限幅（ピクセル）。
    default_max_width: u32,
    #[schemars(range(min = 1,max=u32::MAX))]
    /// MCP 画像取得で max_height を省略したときに適用する上限高さ（ピクセル）。
    default_max_height: u32,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Status {
    #[schemars(length(min = 1))]
    version: &'static str,
    #[schemars(extend("enum"=["windows","linux"]))]
    os: &'static str,
    #[schemars(extend("enum"=["x86_64","aarch64"]))]
    arch: &'static str,
    #[schemars(length(min = 1))]
    /// サーバー起動ごとに変わる起動 ID。
    instance_id: &'static str,
    input: input::InputStatus,
    #[schemars(with = "media::Status<media::Video>")]
    video: media::Status,
    #[schemars(with = "media::Status<media::Audio>")]
    audio: media::Status,
    limits: Limits,
    /// MCP 画像取得で寸法を省略した辺に適用する既定上限。個別の要求で上書きできる。
    mcp: McpDefaults,
    /// 保存を停止したログ出力先ごとの原因。復旧にはサーバーの再起動が必要。
    recording_errors: crate::log::Errors,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Ports {
    devices: Vec<input::Port>,
    mock_available: bool,
}
fn require_mock(enabled: bool) -> Result<()> {
    if !enabled {
        return Err(Error::new(
            crate::Code::MockDisabled,
            "この系統で mock を使うには起動時の設定で有効にしてください",
        ));
    }
    Ok(())
}
impl Server {
    pub async fn status(&self) -> Result<Status> {
        let c = &self.c;
        Ok(Status {
            version: env!("CARGO_PKG_VERSION"),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            instance_id: ids::instance(),
            input: self.input.status().await?,
            video: self.media.status(Kind::Video),
            audio: self.media.status(Kind::Audio),
            limits: Limits {
                max_commands: c.max_commands,
                max_pending_commands: c.max_pending,
                max_wait_us: c.wait_us,
                max_captures: c.max_captures,
                history: c.history,
            },
            mcp: McpDefaults {
                default_max_width: c.max_width,
                default_max_height: c.max_height,
            },
            recording_errors: self.log.status(),
        })
    }
    pub fn wait(&self, n: i64) -> Result<i64> {
        if !(0..=self.c.wait_us).contains(&n) {
            return Err(invalid(format!(
                "wait_us は 0～{} の範囲で指定してください",
                self.c.wait_us
            ))
            .at("/wait_us"));
        }
        Ok(n)
    }
    pub async fn poll(&self, p: Poll) -> Result<input::Report> {
        let wait = self.wait(p.wait_us.unwrap_or(0))?;
        let id = ids::request_number(&p.request_id, p.instance_id.as_deref())?;
        self.input.poll(id, wait).await
    }
    pub async fn cancel(&self, p: Cancel) -> Result<input::Report> {
        let id = ids::request_number(&p.request_id, p.instance_id.as_deref())?;
        self.input.cancel(id).await
    }
    pub async fn cancel_all(&self, guard: InputGuard) -> Result<input::Cancelled> {
        ids::check_instance(guard.instance_id.as_deref())?;
        self.input.cancel_all().await
    }
    pub async fn stop(&self, guard: InputGuard) -> Result<input::Cancelled> {
        ids::check_instance(guard.instance_id.as_deref())?;
        self.input.stop().await
    }
    pub async fn input_connect(&self, a: InputConnect) -> Result<input::InputStatus> {
        let target = a.target()?;
        if matches!(target, input::Target::Mock) {
            require_mock(matches!(self.c.input, Some(input::Target::Mock)))?;
        }
        self.input.connect(target).await
    }
    pub async fn ports(&self) -> Result<Ports> {
        let devices = self
            .closing
            .run_until_cancelled(self.input.list(self.c.timeout_us, &self.log))
            .await
            .ok_or_else(Error::shutting_down)??;
        Ok(Ports {
            devices,
            mock_available: matches!(self.c.input, Some(input::Target::Mock)),
        })
    }
    fn mock_enabled(&self, k: Kind) -> bool {
        let source = match k {
            Kind::Video => &self.c.video,
            Kind::Audio => &self.c.audio,
        };
        source.as_deref() == Some("mock")
    }
    pub async fn video_modes(&self, a: Connect) -> Result<media::VideoModes> {
        self.closing
            .run_until_cancelled(self.media.modes(a.device))
            .await
            .ok_or_else(Error::shutting_down)?
    }
    pub async fn video_connect(&self, a: VideoConnect) -> Result<media::Status> {
        if a.device == "mock" {
            require_mock(self.mock_enabled(Kind::Video))?;
        }
        self.media.connect_mode(Kind::Video, a.device, a.mode).await
    }
    pub async fn media_connect(&self, k: Kind, a: Connect) -> Result<media::Status> {
        if a.device == "mock" {
            require_mock(self.mock_enabled(k))?;
        }
        self.media.connect(k, a.device).await
    }
    pub async fn devices(&self, k: Kind) -> Result<media::Devices> {
        let mut devices = self
            .closing
            .run_until_cancelled(self.media.list(k))
            .await
            .ok_or_else(Error::shutting_down)??;
        if self.mock_enabled(k) {
            devices.devices.push(media::Device {
                device: "mock".into(),
                name: "mock".into(),
            })
        }
        Ok(devices)
    }
}

#[cfg(test)]
#[test]
fn serial_connect_checks_the_target_before_opening_the_port() {
    use serde_json::json;
    let parse = |v| args::<InputConnect>(v)?.target();
    #[cfg(target_os = "linux")]
    let cases = [
        (
            json!({"port":"/dev/ttyUSB0","protocol":"3ds","baud_rate":115200}),
            "3ds:/dev/ttyUSB0:115200",
        ),
        (
            json!({"port":"/dev/serial/by-path/pci-0:1.0","protocol":"ch552"}),
            "ch552:/dev/serial/by-path/pci-0:1.0",
        ),
    ];
    #[cfg(windows)]
    let cases = [
        (
            json!({"port":"COM3","protocol":"3ds","baud_rate":115200}),
            "3ds:COM3:115200",
        ),
        (json!({"port":"COM8","protocol":"ch552"}), "ch552:COM8"),
    ];
    for (request, name) in cases {
        let configured: Config = toml::from_str(&format!("input='{name}'")).unwrap();
        assert_eq!(Some(parse(request).unwrap()), configured.input);
    }
    for v in [
        json!({"port":"COM3:9600","protocol":"ch552"}),
        json!({"port":"COM3","protocol":"3ds","baud_rate":38400}),
        json!({"port":"COM3","protocol":"mock"}),
        json!({"device":"ch552:COM8"}),
    ] {
        assert!(parse(v).is_err())
    }
}
