use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::LazyLock,
};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::FILETIME,
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            SystemInformation::OSVERSIONINFOW,
            Threading::{
                GetProcessHandleCount, GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
                PROCESS_VM_READ,
            },
        },
    },
};

// 模擬信号と同じ QPC の起点と切り捨て単位を使う。
pub fn now() -> i64 {
    static HZ: LazyLock<i64> = LazyLock::new(|| {
        let mut hz = 0;
        // SAFETY: 有効な書き込み先を呼出中保持する。
        assert_ne!(unsafe { QueryPerformanceFrequency(&mut hz) }, 0);
        hz
    });
    let mut ticks = 0;
    // SAFETY: ticks は呼出中有効で、他から参照されない。
    assert_ne!(unsafe { QueryPerformanceCounter(&mut ticks) }, 0);
    (i128::from(ticks) * 1_000_000 / i128::from(*HZ)) as i64
}

pub fn version() -> String {
    let mut v = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: 構造体の長さを設定し、呼出中保持する。
    if unsafe { RtlGetVersion(&mut v) } != 0 {
        return "Windows (build unknown)".into();
    }
    format!(
        "{}.{}.{}",
        v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber
    )
}

pub struct Process(OwnedHandle);

pub fn process(pid: u32) -> io::Result<Process> {
    // SAFETY: 起動した IOTA の照会用に非継承ハンドルを取得する。
    let raw = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess が返した有効なハンドルの所有権を一度だけ移す。
    Ok(Process(unsafe { OwnedHandle::from_raw_handle(raw) }))
}

#[derive(serde::Serialize)]
pub struct Usage {
    pub at_us: i64,
    pub cpu_us: u64,
    pub rss: usize,
    pub private_bytes: usize,
    pub handles: u32,
}

pub fn usage(process: &Process) -> io::Result<Usage> {
    let h = process.0.as_raw_handle();
    let mut handles = 0;
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: 照会中ハンドルを借用。拡張構造体の先頭は基本構造体と共通で実サイズを渡す。
    let ok = unsafe {
        GetProcessMemoryInfo(h, (&raw mut mem).cast(), size_of_val(&mem) as u32) != 0
            && GetProcessHandleCount(h, &mut handles) != 0
            && GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok(Usage {
        at_us: now(),
        cpu_us: (ticks(kernel) + ticks(user)) / 10,
        rss: mem.WorkingSetSize,
        private_bytes: mem.PrivateUsage,
        handles,
    })
}

pub fn cpu() -> Option<String> {
    std::env::var("PROCESSOR_IDENTIFIER").ok()
}
