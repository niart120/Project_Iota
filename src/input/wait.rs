//! 予約と新着要求の早い方で起きる。時刻到達の最終判定は必ず QPC で行う。
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_FAILED},
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent,
        SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
    },
};

pub(super) struct Wake {
    event: OwnedHandle,
    timer: OwnedHandle,
}
impl Wake {
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: 両 API は無名の新しいハンドルを返す。各所有権を一度ずつ OwnedHandle に移す。
        unsafe {
            let event = OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0);
            let timer = OwnedHandle::from_raw_handle(
                CreateWaitableTimerExW(
                    None,
                    None,
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )?
                .0,
            );
            Ok(Self { event, timer })
        }
    }
    pub fn notify(&self) {
        // SAFETY: self が共有されている間、event は閉じられない。
        unsafe { SetEvent(HANDLE(self.event.as_raw_handle())).expect("input event") };
    }
    pub fn wait_until(&self, deadline_us: Option<i64>) -> windows::core::Result<()> {
        let event = HANDLE(self.event.as_raw_handle());
        let timer = HANDLE(self.timer.as_raw_handle());
        let handles = [event, timer];
        // SAFETY: 両ハンドルは self の生存中有効。due は同期呼出し中有効で APC は登録しない。
        unsafe {
            let n = if let Some(deadline) = deadline_us {
                let us = deadline - crate::now();
                if us <= 0 {
                    return Ok(());
                }
                let due = -us.saturating_mul(10);
                SetWaitableTimer(timer, &due, 0, None, None, false)?;
                2
            } else {
                1
            };
            // 最後のクライアントが消えた場合も定期的にチャネル切断を検出する。
            if WaitForMultipleObjects(&handles[..n], false, 1000) == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }
        }
        Ok(())
    }
}
