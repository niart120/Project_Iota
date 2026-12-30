//! USB シリアル。列挙時は sysfs とノードの属性だけを読む。
use super::SerialTarget;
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

fn inspect(path: &Path) -> io::Result<u64> {
    let port = path.to_str().filter(|p| direct(p)).ok_or_else(invalid)?;
    if !super::ports(super::detected()?)
        .iter()
        .any(|p| p.port == port)
    {
        return Err(invalid());
    }
    let meta = path.symlink_metadata()?;
    let dev = meta.rdev();
    let number = format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev));
    let tty = Path::new("/sys/class/tty").join(&port[5..]);
    if !meta.file_type().is_char_device() || fs::read_to_string(tty.join("dev"))?.trim() != number {
        return Err(invalid());
    }
    Ok(dev)
}

pub(super) fn open(target: &SerialTarget) -> io::Result<Box<dyn serialport::SerialPort>> {
    let path = Path::new(&target.port);
    let resolved = if direct(&target.port) {
        path.to_owned()
    } else {
        path.canonicalize()?
    };
    let dev = inspect(&resolved)?;
    let port = serialport::new(resolved.to_string_lossy(), target.baud_rate())
        .timeout(Duration::from_millis(250))
        .open_native()?;
    // 接続直後の全解除より前に、開いた fd と列挙時のデバイス番号を照合する。
    if fs::metadata(format!("/proc/self/fd/{}", port.as_raw_fd()))?.rdev() != dev {
        return Err(invalid());
    }
    Ok(Box::new(port))
}
