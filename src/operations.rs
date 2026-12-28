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
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Device")]
pub struct Connect {
    #[schemars(length(min = 1))]
    /// list の device をそのまま指定する。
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
#[schemars(extend("not"={"pattern":"[^A-Z0-9]"}))]
/// COM1～COM65535。先頭ゼロなし。
pub(crate) struct PortName(
    #[schemars(regex(
        pattern = r"^COM([1-9][0-9]{0,3}|[1-5][0-9]{4}|6[0-4][0-9]{3}|65[0-4][0-9]{2}|655[0-2][0-9]|6553[0-5])$"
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
    #[schemars(length(min = 1))]
    /// dispatch が返した request_id をそのまま渡す。再起動後は無効。
    pub request_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    #[schemars(length(min = 1))]
    /// dispatch が返した request_id をそのまま渡す。再起動後は無効。
    pub request_id: String,
    #[schemars(with="i64",default,extend("default"=0),range(min=0,max=i64::MAX))]
    /// 最大待機時間（µs）。status の limits.max_wait_us 以下。0 は即時判定。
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
    /// この観測だけの上限ピクセル数。縦横比を保ち、拡大しない。
    pub max_width: Option<u32>,
    #[schemars(with="Dimension",default,transform=crate::operations::no_null_default)]
    /// この観測だけの上限ピクセル数。縦横比を保ち、拡大しない。
    pub max_height: Option<u32>,
    #[schemars(with="i64",default,transform=crate::operations::no_null_default,range(min=0,max=i64::MAX))]
    /// この QPC 時刻（µs）を厳密に超えた画像を待つ。
    pub after_us: Option<i64>,
    #[schemars(with="i64",default,transform=crate::operations::no_null_default,range(min=0,max=i64::MAX))]
    /// 最大待機時間（µs）。status の limits.max_wait_us 以下。0 は即時判定。単独の正値では要求時刻より後の画像を待つ。
    pub wait_us: Option<i64>,
}
impl Observe {
    pub fn checked(self) -> Result<Self> {
        if self.max_width == Some(0) {
            return Err(invalid("max_width >= 1").at("/max_width"));
        }
        if self.max_height == Some(0) {
            return Err(invalid("max_height >= 1").at("/max_height"));
        }
        if self.after_us.is_some_and(|n| n < 0) {
            return Err(invalid("after_us >= 0").at("/after_us"));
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
    #[schemars(extend("const" = "QPC"))]
    clock: &'static str,
    #[schemars(range(min=0,max=i64::MAX))]
    now_us: i64,
}
pub fn clock() -> Clock {
    Clock {
        clock: "QPC",
        now_us: now(),
    }
}
#[derive(Serialize, schemars::JsonSchema)]
struct Limits {
    #[schemars(range(min = 1))]
    max_commands: usize,
    #[schemars(range(min = 1))]
    max_pending_commands: usize,
    #[schemars(range(min=0,max=i64::MAX))]
    max_wait_us: i64,
    #[schemars(range(min = 1))]
    max_captures: usize,
    #[schemars(range(min = 1))]
    history: usize,
}
#[derive(Serialize, schemars::JsonSchema)]
struct McpDefaults {
    #[schemars(range(min = 1,max=u32::MAX))]
    default_max_width: u32,
    #[schemars(range(min = 1,max=u32::MAX))]
    default_max_height: u32,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Status {
    #[schemars(length(min = 1))]
    version: &'static str,
    #[schemars(length(min = 1))]
    /// 起動ごとに変わるサーバー識別子。
    instance_id: &'static str,
    input: input::InputStatus,
    #[schemars(with = "media::Status<media::Video>")]
    video: media::Status,
    #[schemars(with = "media::Status<media::Audio>")]
    audio: media::Status,
    limits: Limits,
    /// MCP で寸法を省略した辺にだけ適用する既定値。個別の要求で上書き可能。
    mcp: McpDefaults,
    /// 記録を停止した出力先ごとのエラー。復旧には再起動が必要。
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
            return Err(invalid(format!("wait_us outside 0..={}", self.c.wait_us)).at("/wait_us"));
        }
        Ok(n)
    }
    pub async fn poll(&self, p: Poll) -> Result<input::Report> {
        self.input
            .poll(
                ids::request_number(&p.request_id)?,
                self.wait(p.wait_us.unwrap_or(0))?,
            )
            .await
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
            .run_until_cancelled(self.input.list(self.c.timeout_us))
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
    let parse = |v| args::<InputConnect>(v)?.target().map(|t| t.to_string());
    assert_eq!(
        parse(json!({"port":"COM3","protocol":"3ds","baud_rate":115200})).unwrap(),
        "3ds:COM3:115200"
    );
    assert_eq!(
        parse(json!({"port":"COM8","protocol":"ch552"})).unwrap(),
        "ch552:COM8"
    );
    for v in [
        json!({"port":"COM3:9600","protocol":"ch552"}),
        json!({"port":"COM3","protocol":"3ds","baud_rate":38400}),
        json!({"port":"COM3","protocol":"mock"}),
        json!({"device":"ch552:COM8"}),
    ] {
        assert!(parse(v).is_err())
    }
}

#[test]
fn serial_matrix_before_open() {
    check_serial_matrix(args::<InputConnect>);
}
#[cfg(test)]
pub(crate) fn check_serial_matrix(decode: impl Fn(Value) -> Result<InputConnect>) {
    use serde_json::json;
    for protocol in ["ch552", "3ds", "pokecon"] {
        for n in [0, 1, 65535, 65536] {
            for rate in [
                None,
                Some(0),
                Some(9600),
                Some(19200),
                Some(38400),
                Some(57600),
                Some(115200),
            ] {
                let mut request = json!({"protocol":protocol,"port":format!("COM{n}")});
                let mut name = format!("{protocol}:COM{n}");
                if let Some(rate) = rate {
                    request["baud_rate"] = json!(rate);
                    name.push_str(&format!(":{rate}"));
                }
                let valid = matches!(n, 1 | 65535)
                    && rate != Some(0)
                    && (matches!(rate, None | Some(9600))
                        || protocol == "pokecon"
                        || (protocol == "3ds" && rate != Some(38400)));
                let parse = |v| decode(v)?.target();
                let configured = toml::from_str::<Config>(&format!("input='{name}'"))
                    .ok()
                    .and_then(|c| c.input);
                let target = parse(request.clone()).ok();
                assert_eq!(configured, target, "{request}");
                assert_eq!(
                    target.map(|t| t.to_string()),
                    valid.then_some(name),
                    "{request}"
                );
                request["device"] = json!("mock");
                assert!(parse(request).is_err());
            }
        }
    }
}
