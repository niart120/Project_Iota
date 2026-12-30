#[cfg(windows)]
pub const NAME: &str = "QPC";
#[cfg(target_os = "linux")]
pub const NAME: &str = "CLOCK_MONOTONIC";

#[cfg(target_os = "linux")]
pub fn now() -> i64 {
    use rustix::time::{ClockId, clock_gettime};
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec * 1_000_000 + t.tv_nsec / 1_000
}

#[cfg(windows)]
pub use win::now;
#[cfg(windows)]
mod win {
    use std::sync::LazyLock;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static HZ: LazyLock<i64> = LazyLock::new(|| {
        let mut hz = 0;
        // SAFETY: hz is writable for the duration of this synchronous call.
        unsafe { QueryPerformanceFrequency(&mut hz) }.expect("QPC frequency");
        hz
    });
    pub fn now() -> i64 {
        let mut ticks = 0;
        // SAFETY: ticks is a valid, exclusive output location.
        unsafe { QueryPerformanceCounter(&mut ticks) }.expect("QPC");
        (i128::from(ticks) * 1_000_000 / i128::from(*HZ)) as i64
    }
}
