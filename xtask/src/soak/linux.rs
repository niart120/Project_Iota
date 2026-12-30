use std::{fs, io, path::PathBuf};

pub fn now() -> i64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec * 1_000_000 + t.tv_nsec / 1_000
}

pub fn version() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

pub struct Process(PathBuf);

pub fn process(pid: u32) -> io::Result<Process> {
    let path = PathBuf::from("/proc").join(pid.to_string());
    fs::metadata(&path)?;
    Ok(Process(path))
}

#[derive(serde::Serialize)]
pub struct Usage {
    pub at_us: i64,
    pub cpu_us: u64,
    pub rss: usize,
    pub private_bytes: usize,
    pub fds: usize,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "procfs の資源情報が不正です")
}

fn cpu_ticks(stat: &str) -> io::Result<u64> {
    // comm は空白や ')' を含み得る。最後の ')' に続く state が第 3 フィールド。
    let mut fields = stat
        .rsplit_once(')')
        .ok_or_else(invalid)?
        .1
        .split_whitespace()
        .skip(11);
    let mut next = || {
        fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    next()?.checked_add(next()?).ok_or_else(invalid)
}

fn kb(text: &str, name: &str) -> io::Result<usize> {
    text.lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.trim().strip_suffix(" kB"))
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_mul(1024))
        .ok_or_else(invalid)
}

pub fn usage(process: &Process) -> io::Result<Usage> {
    let root = &process.0;
    let ticks = cpu_ticks(&fs::read_to_string(root.join("stat"))?)?;
    let hz = rustix::param::clock_ticks_per_second();
    let cpu_us = (u128::from(ticks) * 1_000_000 / u128::from(hz)) as u64;
    let mem = fs::read_to_string(root.join("smaps_rollup"))?;
    let rss = kb(&mem, "Rss:")?;
    let private_bytes = kb(&mem, "Private_Clean:")? + kb(&mem, "Private_Dirty:")?;
    let fds = fs::read_dir(root.join("fd"))?.try_fold(0, |n, e| e.map(|_| n + 1))?;
    Ok(Usage {
        at_us: now(),
        cpu_us,
        rss,
        private_bytes,
        fds,
    })
}

pub fn cpu() -> Option<String> {
    let info = fs::read_to_string("/proc/cpuinfo").ok()?;
    info.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        matches!(key.trim(), "model name" | "Hardware" | "Model").then(|| value.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_name_does_not_shift_cpu_fields() {
        assert_eq!(
            cpu_ticks("1 (a ) b) S 4 5 6 7 8 9 10 11 12 13 14 15 16").unwrap(),
            29
        );
        assert!(cpu_ticks("1 (truncated) R 1").is_err());
        assert_eq!(
            kb("Private_Dirty:   42 kB\n", "Private_Dirty:").unwrap(),
            43008
        );
    }
}
