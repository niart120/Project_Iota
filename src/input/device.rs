//! シリアルポートは入力スレッドが接続から切断まで所有する。
#[cfg(target_os = "linux")]
mod usb;
use super::{Capabilities, Port, State, TouchSize, invalid};
use crate::{Error, Result, now};
#[cfg(windows)]
use std::time::Duration;
use std::{fmt, io::Write};
#[cfg(target_os = "linux")]
use usb::valid_port;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Protocol {
    Mock,
    Ch552,
    PokeCon,
    ThreeDs,
}

const SWITCH: &[&str] = &[
    "Y", "B", "A", "X", "L", "R", "ZL", "ZR", "MINUS", "PLUS", "LS", "RS", "HOME", "CAPTURE",
];
// 下位4ビットは十字キー。bit13は未使用。
const THREE_DS: &[&str] = &[
    "A", "B", "X", "Y", "L", "R", "HOME", "START", "SELECT", "", "ZL", "ZR",
];

pub(super) fn known_button(name: &str) -> bool {
    !name.is_empty() && (SWITCH.contains(&name) || THREE_DS.contains(&name))
}

impl Protocol {
    pub(super) fn supports(self, name: &str) -> bool {
        match self {
            Self::Mock => known_button(name),
            Self::ThreeDs => !name.is_empty() && THREE_DS.contains(&name),
            Self::Ch552 | Self::PokeCon => SWITCH.contains(&name),
        }
    }
    pub(super) fn capabilities(self) -> Capabilities {
        let mut buttons: Vec<_> = SWITCH
            .iter()
            .chain(THREE_DS)
            .copied()
            .filter(|name| self.supports(name))
            .collect();
        buttons.sort_unstable();
        buttons.dedup();
        Capabilities {
            buttons,
            dpad: true,
            sticks: ["left", "right"],
            touch: self.touch().then_some(TouchSize {
                width: 320,
                height: 240,
            }),
        }
    }
    pub(super) fn touch(self) -> bool {
        matches!(self, Self::Mock | Self::ThreeDs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "String")]
pub(crate) enum Target {
    Mock,
    Serial(SerialTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SerialTarget {
    protocol: Protocol,
    port: String,
    // 既定値を明示した場合も、状態と記録には指定どおりに残す。
    rate: Option<u32>,
}

impl SerialTarget {
    fn baud_rate(&self) -> u32 {
        self.rate.unwrap_or(match self.protocol {
            Protocol::ThreeDs => 115200,
            _ => 9600,
        })
    }
}

#[derive(Clone, serde::Serialize, schemars::JsonSchema)]
#[serde(tag = "protocol", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum InputTarget {
    #[schemars(title = "Ch552Target")]
    Ch552 {
        #[schemars(with = "crate::operations::PortName")]
        port: String,
        #[schemars(extend("enum"=Target::CH552_RATES))]
        baud_rate: u32,
    },
    #[schemars(title = "PokeConTarget")]
    PokeCon {
        #[schemars(with = "crate::operations::PortName")]
        port: String,
        #[schemars(extend("enum"=Target::POKECON_RATES))]
        baud_rate: u32,
    },
    #[serde(rename = "3ds")]
    #[schemars(title = "ThreeDsTarget")]
    ThreeDs {
        #[schemars(with = "crate::operations::PortName")]
        port: String,
        #[schemars(extend("enum"=Target::THREE_DS_RATES))]
        baud_rate: u32,
    },
    #[serde(untagged)]
    #[schemars(title = "MockTarget")]
    Mock {
        #[schemars(extend("const"="mock"))]
        device: &'static str,
    },
}

impl Target {
    pub(crate) const CH552_RATES: &[u32] = &[9600];
    pub(crate) const POKECON_RATES: &[u32] = &[9600, 19200, 38400, 57600, 115200];
    pub(crate) const THREE_DS_RATES: &[u32] = &[9600, 19200, 57600, 115200];

    fn resolved(&self) -> InputTarget {
        let Self::Serial(s) = self else {
            return InputTarget::Mock { device: "mock" };
        };
        let port = s.port.clone();
        let baud_rate = s.baud_rate();
        match s.protocol {
            Protocol::Ch552 => InputTarget::Ch552 { port, baud_rate },
            Protocol::PokeCon => InputTarget::PokeCon { port, baud_rate },
            Protocol::ThreeDs => InputTarget::ThreeDs { port, baud_rate },
            Protocol::Mock => unreachable!("serial target"),
        }
    }

    fn protocol(&self) -> Protocol {
        match self {
            Self::Mock => Protocol::Mock,
            Self::Serial(s) => s.protocol,
        }
    }

    pub(crate) fn serial(protocol: &str, port: String, rate: Option<u32>) -> Result<Self> {
        let (protocol, rates): (Protocol, &[u32]) = match protocol {
            "ch552" => (Protocol::Ch552, Self::CH552_RATES),
            "pokecon" => (Protocol::PokeCon, Self::POKECON_RATES),
            "3ds" => (Protocol::ThreeDs, Self::THREE_DS_RATES),
            _ => {
                return Err(invalid(
                    "protocol は ch552、pokecon、3ds のいずれかを指定してください",
                )
                .at("/protocol"));
            }
        };
        if rate.is_some_and(|n| !rates.contains(&n)) {
            return Err(invalid("この通信方式では指定した通信速度を使えません").at("/baud_rate"));
        }
        if !valid_port(&port) {
            let message = if cfg!(windows) {
                "COM1～COM65535 を指定してください"
            } else {
                "Linux の USB シリアルポートを指定してください"
            };
            return Err(invalid(message).at("/port"));
        }
        Ok(Self::Serial(SerialTarget {
            protocol,
            port,
            rate,
        }))
    }
}

impl TryFrom<String> for Target {
    type Error = String;

    fn try_from(name: String) -> std::result::Result<Self, String> {
        if name == "mock" {
            return Ok(Self::Mock);
        }
        let bad = || format!("input = {name:?}: mock または 方式:ポート[:速度] を指定してください");
        let (protocol, tail) = name.split_once(':').ok_or_else(bad)?;
        let (port, rate) = match tail.rsplit_once(':') {
            Some((_, raw))
                if tail.starts_with("/dev/serial/") && !raw.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (tail, None)
            }
            Some((port, raw)) => {
                let rate = raw.parse::<u32>().map_err(|_| bad())?;
                if raw != rate.to_string() {
                    return Err(bad());
                }
                (port, Some(rate))
            }
            None => (tail, None),
        };
        Self::serial(protocol, port.into(), rate)
            .map_err(|e| format!("input = {name:?}: {}", e.detail))
    }
}

impl Target {
    fn protocol_name(&self) -> &'static str {
        match self.protocol() {
            Protocol::Mock => "mock",
            Protocol::Ch552 => "ch552",
            Protocol::PokeCon => "pokecon",
            Protocol::ThreeDs => "3ds",
        }
    }
}
impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.protocol_name())?;
        if let Self::Serial(s) = self {
            write!(f, ":{}", s.port)?;
            if let Some(rate) = s.rate {
                write!(f, ":{rate}")?;
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn valid_port(port: &str) -> bool {
    port.strip_prefix("COM")
        .and_then(|n| n.parse::<u16>().ok())
        .is_some_and(|n| n > 0 && port == format!("COM{n}"))
}

// 列挙だけでファームウェアは判断できない。シリアルポートを開かずに OS の属性を返す。
fn ports(detected: Vec<serialport::SerialPortInfo>) -> Vec<Port> {
    let mut ports = Vec::new();
    for info in detected {
        #[cfg(windows)]
        let port = info.port_name.to_ascii_uppercase();
        #[cfg(target_os = "linux")]
        let port = info.port_name;
        if !valid_port(&port) {
            continue;
        }
        let (name, vid, pid) = match info.port_type {
            serialport::SerialPortType::UsbPort(usb) => (
                usb.product.filter(|name| !name.trim().is_empty()),
                Some(format!("{:04X}", usb.vid)),
                Some(format!("{:04X}", usb.pid)),
            ),
            serialport::SerialPortType::BluetoothPort => continue,
            #[cfg(windows)]
            _ => (None, None, None),
            #[cfg(target_os = "linux")]
            _ => continue,
        };
        ports.push(Port {
            port,
            name,
            vid,
            pid,
        });
    }
    ports.sort_by(|a, b| {
        a.port
            .cmp(&b.port)
            .then_with(|| b.vid.is_some().cmp(&a.vid.is_some()))
    });
    ports.dedup_by(|a, b| a.port == b.port);
    ports
}

pub(super) fn list() -> Result<Vec<Port>> {
    detected()
        .map(ports)
        .map_err(|e| Error::new(crate::Code::DeviceError, e))
}

fn detected() -> serialport::Result<Vec<serialport::SerialPortInfo>> {
    // serialport 4 の Linux 列挙は sysfs がない場合に panic するため先に確認。
    #[cfg(target_os = "linux")]
    std::fs::read_dir("/sys/class/tty")?;
    serialport::available_ports()
}

pub(super) struct Device {
    pub name: String,
    pub target: InputTarget,
    pub protocol: Protocol,
    port: Option<Box<dyn serialport::SerialPort>>,
    #[cfg(test)]
    pub fail: bool,
}

impl Device {
    pub fn open(target: &Target) -> Result<Self> {
        let name = target.to_string();
        let port = match target {
            Target::Mock => None,
            #[cfg(target_os = "linux")]
            Target::Serial(s) => Some(
                usb::open(s)
                    .map_err(|e| Error::new(crate::Code::DeviceError, format!("{name}: {e}")))?,
            ),
            #[cfg(windows)]
            Target::Serial(s) => Some(
                serialport::new(&s.port, s.baud_rate())
                    .timeout(Duration::from_millis(250))
                    .open()
                    .map_err(|e| Error::new(crate::Code::DeviceError, format!("{name}: {e}")))?,
            ),
        };
        Ok(Self {
            name,
            protocol: target.protocol(),
            target: target.resolved(),
            port,
            #[cfg(test)]
            fail: false,
        })
    }
    pub fn check(&self) -> serialport::Result<()> {
        if let Some(port) = &self.port {
            port.bytes_to_read()?;
        }
        Ok(())
    }
    pub fn send(&mut self, state: &State) -> (i64, std::io::Result<()>) {
        #[cfg(test)]
        if self.fail {
            return (now(), Err(std::io::Error::other("mock write failure")));
        }
        let Some(port) = &mut self.port else {
            return (now(), Ok(()));
        };
        let bytes = encode(self.protocol, state);
        let sent = now();
        (sent, port.write_all(&bytes))
    }
}

fn axis(value: i8) -> u8 {
    let x = i32::from(value);
    if x < 0 {
        (128 - (-x * 128 + 50) / 100) as u8
    } else {
        (128 + (x * 127 + 50) / 100) as u8
    }
}
fn slide(value: u8) -> u8 {
    let n = f64::from(value);
    (if value <= 128 {
        255. - n * 127. / 128.
    } else {
        128. - (n - 128.) * 128. / 127.
    })
    .round_ties_even() as u8
}
fn cstick(value: u8) -> u8 {
    if value == 127 {
        0
    } else {
        value.wrapping_sub(128)
    }
}

fn encode(protocol: Protocol, state: &State) -> Vec<u8> {
    let [lx, ly] = state.left.map(axis);
    let [rx, ry] = state.right.map(axis);
    let hat = state.dpad as u8;
    let mask = |names: &[&str]| {
        names.iter().enumerate().fold(0u16, |bits, (i, name)| {
            bits | (u16::from(state.buttons.contains(*name)) << i)
        })
    };
    if protocol == Protocol::ThreeDs {
        let [lo, hi] =
            ((mask(THREE_DS) << 4) | [8, 12, 4, 6, 2, 3, 1, 9, 0][usize::from(hat)]).to_le_bytes();
        let (touch, x, y) = match state.touch.as_deref().unwrap_or_default() {
            [x, y] => (1, *x, *y),
            _ => (0, 0, 0),
        };
        vec![
            0xa1,
            lo,
            hi,
            0xa2,
            slide(lx),
            slide(ly),
            0xa4,
            cstick(rx),
            cstick(ry),
            0xb2,
            touch,
            (x >> 8) as u8,
            x as u8,
            y as u8,
        ]
    } else {
        let bits = mask(SWITCH);
        if protocol == Protocol::Ch552 {
            let [lo, hi] = bits.to_le_bytes();
            vec![0xab, lo, hi, hat, lx, ly, rx, ry, 0, 0, 0]
        } else {
            format!(
                "0X{:X} {hat:X} {lx:X} {ly:X} {rx:X} {ry:X}\r\n",
                3 | bits << 2
            )
            .into_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol::*, *};
    use crate::input::Dpad;

    #[test]
    fn detected_ports_have_no_inferred_protocol_and_keep_usb_metadata() {
        use serialport::{SerialPortInfo, SerialPortType::*, UsbPortInfo};
        let detected = |name: &str, kind| SerialPortInfo {
            port_name: name.to_owned(),
            port_type: kind,
        };
        let list = ports(vec![
            detected("COM2", Unknown),
            detected(
                if cfg!(windows) {
                    "com2"
                } else {
                    "/dev/ttyUSB0"
                },
                UsbPort(UsbPortInfo {
                    vid: 0xac,
                    pid: 0x1e0f,
                    product: Some("USB Serial".into()),
                    manufacturer: None,
                    serial_number: None,
                }),
            ),
            detected("COM3", PciPort),
            detected("COM4", BluetoothPort),
            detected("COM0", Unknown),
            detected("/dev/ttyACM1", Unknown),
            detected("/dev/ttyUSB2", PciPort),
        ]);
        #[cfg(target_os = "linux")]
        assert_eq!(
            serde_json::json!(list),
            serde_json::json!([
                {"port":"/dev/ttyUSB0","name":"USB Serial","vid":"00AC","pid":"1E0F"}
            ])
        );
        #[cfg(windows)]
        assert_eq!(
            serde_json::json!(list),
            serde_json::json!([
                {"port":"COM2","name":"USB Serial","vid":"00AC","pid":"1E0F"},
                {"port":"COM3","name":null,"vid":null,"pid":null}
            ])
        );
    }
    #[test]
    fn advertised_buttons_and_single_button_frames() {
        // 機器ごとの送信値。0 はそのボタンを持たない機種。
        let buttons: &[(&str, u16, u16)] = &[
            ("A", 0x0004, 0x0010),
            ("B", 0x0002, 0x0020),
            ("X", 0x0008, 0x0040),
            ("Y", 0x0001, 0x0080),
            ("L", 0x0010, 0x0100),
            ("R", 0x0020, 0x0200),
            ("ZL", 0x0040, 0x4000),
            ("ZR", 0x0080, 0x8000),
            ("HOME", 0x1000, 0x0400),
            ("MINUS", 0x0100, 0),
            ("PLUS", 0x0200, 0),
            ("LS", 0x0400, 0),
            ("RS", 0x0800, 0),
            ("CAPTURE", 0x2000, 0),
            ("START", 0, 0x0800),
            ("SELECT", 0, 0x1000),
        ];
        for protocol in [Ch552, PokeCon, ThreeDs, Mock] {
            let mut caps = protocol.capabilities();
            let mut expected = Vec::new();
            for &(name, switch, ds) in buttons {
                let supported = match protocol {
                    Ch552 | PokeCon => switch != 0,
                    ThreeDs => ds != 0,
                    Mock => true,
                };
                assert_eq!(protocol.supports(name), supported, "{protocol:?} {name}");
                if supported {
                    expected.push(name);
                }
            }
            caps.buttons.sort_unstable();
            expected.sort_unstable();
            assert_eq!(caps.buttons, expected);
            assert_eq!(caps.touch.is_some(), matches!(protocol, ThreeDs | Mock));
            assert!(caps.dpad);
            assert_eq!(caps.sticks, ["left", "right"]);
        }
        for &(name, switch, ds) in buttons {
            let mut s = State::default();
            s.buttons.insert(name.into());
            if switch != 0 {
                assert_eq!(encode(Ch552, &s)[1..3], switch.to_le_bytes(), "{name}");
                assert_eq!(
                    encode(PokeCon, &s),
                    format!("0X{:X} 8 80 80 80 80\r\n", (switch << 2) | 3).as_bytes(),
                    "{name}"
                );
            }
            if ds != 0 {
                assert_eq!(encode(ThreeDs, &s)[1..3], ds.to_le_bytes(), "{name}");
            }
        }
    }
    #[test]
    fn dpad_frames() {
        use Dpad::*;
        for (dpad, hat, ds) in [
            (Up, 0, 8),
            (UpRight, 1, 12),
            (Right, 2, 4),
            (DownRight, 3, 6),
            (Down, 4, 2),
            (DownLeft, 5, 3),
            (Left, 6, 1),
            (UpLeft, 7, 9),
            (Center, 8, 0),
        ] {
            let state = State {
                dpad,
                ..Default::default()
            };
            assert_eq!(encode(Ch552, &state)[3], hat);
            assert_eq!(
                encode(PokeCon, &state),
                format!("0X3 {hat} 80 80 80 80\r\n").as_bytes()
            );
            assert_eq!(encode(ThreeDs, &state)[1], ds);
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_serial_paths_and_rate_suffix() {
        for name in [
            "ch552:/dev/ttyACM0",
            "pokecon:/dev/ttyUSB10:115200",
            "3ds:/dev/serial/by-id/usb-ACME_1-if00-port0",
            "3ds:/dev/serial/by-path/pci-0000:00:14.0-usb-0:3:1.0-port0:19200",
            "ch552:/dev/serial/by-path/platform-x-usb-0:4:1.0",
        ] {
            let target = Target::try_from(name.to_owned()).unwrap();
            assert_eq!(target.to_string(), name);
        }
        for path in [
            "COM6",
            "/dev/ttyS0",
            "/dev/ttyUSB",
            "/dev/ttyUSB-1",
            "/dev/ttyACM1\n",
            "/dev/pts/0",
            "/dev/serial/by-id/..",
            "/dev/serial/by-path/",
            "/dev/serial/by-id/foo/../ttyACM1",
            "/dev/serial/by-id/a\0b",
            "/dev/null",
        ] {
            assert!(
                Target::serial("ch552", path.into(), None).is_err(),
                "{path}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pseudo_terminal_receives_press_and_neutral_for_each_protocol() {
        use serialport::SerialPort;
        use std::io::Read;
        for protocol in [Ch552, PokeCon, ThreeDs] {
            let (mut reader, writer) = serialport::TTYPort::pair().unwrap();
            reader
                .set_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            let mut dev = Device::open(&Target::Mock).unwrap();
            dev.protocol = protocol;
            dev.port = Some(Box::new(writer));
            let mut pressed = State::default();
            pressed.buttons.insert("A".into());
            for state in [State::default(), pressed, State::default()] {
                dev.send(&state).1.unwrap();
                let expected = encode(protocol, &state);
                let mut frame = vec![0; expected.len()];
                reader.read_exact(&mut frame).unwrap();
                assert_eq!(frame, expected);
            }
        }
    }

    #[test]
    fn explicit_baud_rates() {
        for (protocol, allowed) in [
            ("ch552", &[9600][..]),
            ("pokecon", &[9600, 19200, 38400, 57600, 115200]),
            ("3ds", &[9600, 19200, 57600, 115200]),
        ] {
            for rate in [0, 9600, 19200, 38400, 57600, 115200, 230400] {
                assert_eq!(
                    Target::serial(
                        protocol,
                        if cfg!(windows) {
                            "COM1"
                        } else {
                            "/dev/ttyACM1"
                        }
                        .into(),
                        Some(rate)
                    )
                    .is_ok(),
                    allowed.contains(&rate),
                    "{protocol} {rate}"
                );
            }
        }
    }
    #[cfg(windows)]
    #[test]
    fn ports_are_explicit_and_baud_rates_match_firmware() {
        for (name, protocol, baud) in [
            ("3ds:COM43", ThreeDs, 115200),
            ("pokecon:COM1", PokeCon, 9600),
            ("pokecon:COM1:38400", PokeCon, 38400),
            ("ch552:COM65535", Ch552, 9600),
            ("3ds:COM43:115200", ThreeDs, 115200),
        ] {
            let target = Target::try_from(name.to_owned()).unwrap();
            assert_eq!(target.to_string(), name);
            let info = serde_json::json!(target.resolved());
            assert_eq!(info["baud_rate"], baud);
            assert_eq!(info["protocol"], name.split(':').next().unwrap());
            assert_eq!(info["port"], name.split(':').nth(1).unwrap());
            let Target::Serial(s) = target else { panic!() };
            assert_eq!((s.protocol, s.baud_rate()), (protocol, baud));
        }
        for bad in [
            "ch552:COM3:115200",
            "3ds:COM2:38400",
            "pokecon:COM0",
            "ch552:COM65536",
            "3ds:COM+2",
            "mock:COM2",
            "3ds:COM02",
            "3ds:COM2:09600",
            "3ds:COM2:+9600",
            "3ds:COM2:9600:9600",
            "3ds:COM2:",
            "ch552:COM2\0",
        ] {
            assert!(Target::try_from(bad.to_owned()).is_err(), "{bad}");
        }
    }
    #[test]
    fn neutral_frames() {
        let s = State::default();
        assert_eq!(
            encode(Ch552, &s),
            [0xab, 0, 0, 8, 128, 128, 128, 128, 0, 0, 0]
        );
        assert_eq!(encode(PokeCon, &s), b"0X3 8 80 80 80 80\r\n");
        assert_eq!(
            encode(ThreeDs, &s),
            [0xa1, 0, 0, 0xa2, 128, 128, 0xa4, 0, 0, 0xb2, 0, 0, 0, 0]
        );
    }
    #[test]
    fn complete_frames() {
        let mut s = State {
            left: [-100, 100],
            right: [-50, 50],
            dpad: Dpad::UpRight,
            ..Default::default()
        };
        for name in ["A", "PLUS", "CAPTURE"] {
            s.buttons.insert(name.into());
        }
        assert_eq!(
            encode(Ch552, &s),
            [0xab, 4, 0x22, 1, 0, 255, 64, 192, 0, 0, 0]
        );
        assert_eq!(encode(PokeCon, &s), b"0X8813 1 0 FF 40 C0\r\n");
        s.buttons.clear();
        for name in ["A", "START"] {
            s.buttons.insert(name.into());
        }
        s.left = [-50, 50];
        s.right = [-1, 100];
        s.touch = Some(vec![319, 239]);
        assert_eq!(
            encode(ThreeDs, &s),
            [
                0xa1, 0x1c, 8, 0xa2, 192, 63, 0xa4, 0, 127, 0xb2, 1, 1, 63, 239
            ]
        );
    }
}
