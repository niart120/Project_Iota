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
