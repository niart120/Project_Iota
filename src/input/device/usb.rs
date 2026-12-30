//! USB シリアル。列挙時は sysfs とノードの属性だけを読む。
use super::{Port, SerialTarget};
use std::{
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        io::AsRawFd,
    },
    path::Path,
    time::Duration,
};

fn direct(port: &str) -> bool {
    ["/dev/ttyUSB", "/dev/ttyACM"].iter().any(|prefix| {
        port.strip_prefix(prefix)
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub(super) fn valid_port(port: &str) -> bool {
    direct(port)
        || ["/dev/serial/by-id/", "/dev/serial/by-path/"]
            .iter()
            .any(|prefix| {
                port.strip_prefix(prefix).is_some_and(|id| {
                    !id.is_empty()
                        && !matches!(id, "." | "..")
                        && !id.contains('/')
                        && !id
                            .chars()
                            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                })
            })
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "USB シリアル機器を確認できません",
    )
}

fn inspect(path: &Path) -> io::Result<(Port, u64)> {
    let port = path.to_str().filter(|p| direct(p)).ok_or_else(invalid)?;
    let meta = path.symlink_metadata()?;
    if !meta.file_type().is_char_device() {
        return Err(invalid());
    }
    let tty = Path::new("/sys/class/tty")
        .join(&port[5..])
        .canonicalize()?;
    usb_port(port, &tty, meta.rdev())
}

fn usb_port(port: &str, tty: &Path, dev: u64) -> io::Result<(Port, u64)> {
    let number = format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev));
    if fs::read_to_string(tty.join("dev"))?.trim() != number {
        return Err(invalid());
    }
    let usb = tty
        .ancestors()
        .find(|dir| {
            fs::read_to_string(dir.join("uevent"))
                .is_ok_and(|s| s.lines().any(|l| l == "DEVTYPE=usb_device"))
        })
        .ok_or_else(invalid)?;
    let hex = |file: &str| -> io::Result<Option<String>> {
        let value = fs::read_to_string(usb.join(file))?;
        let id = u16::from_str_radix(value.trim(), 16).map_err(|_| invalid())?;
        Ok(Some(format!("{id:04X}")))
    };
    Ok((
        Port {
            port: port.to_owned(),
            name: fs::read_to_string(usb.join("product"))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            vid: hex("idVendor")?,
            pid: hex("idProduct")?,
        },
        dev,
    ))
}

#[test]
fn enumeration_requires_matching_tty_and_usb_parent_without_opening_a_node() {
    let root = tempfile::tempdir().unwrap();
    let usb = root.path();
    let tty = usb.join("interface/tty/ttyUSB2");
    fs::create_dir_all(&tty).unwrap();
    fs::write(tty.join("dev"), "188:2\n").unwrap();
    fs::write(usb.join("idVendor"), "00ac\n").unwrap();
    fs::write(usb.join("idProduct"), "1e0f\n").unwrap();
    let read = |minor| usb_port("/dev/ttyUSB2", &tty, rustix::fs::makedev(188, minor));
    assert!(read(2).is_err());
    fs::write(usb.join("uevent"), "DEVTYPE=usb_device\n").unwrap();
    assert!(read(3).is_err());
    let port = read(2).unwrap().0;
    assert_eq!(port.vid.as_deref(), Some("00AC"));
    assert_eq!(port.pid.as_deref(), Some("1E0F"));
    assert!(port.name.is_none());
}

pub(in crate::input) fn list() -> crate::Result<Vec<Port>> {
    let mut ports = Vec::new();
    let entries =
        fs::read_dir("/dev").map_err(|e| crate::Error::new(crate::Code::DeviceError, e))?;
    for entry in entries.flatten() {
        if let Ok((port, _)) = inspect(&entry.path()) {
            ports.push(port);
        }
    }
    ports.sort_by(|a, b| a.port.cmp(&b.port));
    Ok(ports)
}

pub(super) fn open(target: &SerialTarget) -> io::Result<Box<dyn serialport::SerialPort>> {
    let path = Path::new(&target.port);
    let resolved = if direct(&target.port) {
        path.to_owned()
    } else {
        path.canonicalize()?
    };
    let (info, dev) = inspect(&resolved)?;
    let port = serialport::new(&info.port, target.baud_rate())
        .timeout(Duration::from_millis(250))
        .open_native()?;
    // 接続直後の全解除より前に、開いた fd と列挙時のデバイス番号を照合する。
    if fs::metadata(format!("/proc/self/fd/{}", port.as_raw_fd()))?.rdev() != dev {
        return Err(invalid());
    }
    Ok(Box::new(port))
}
