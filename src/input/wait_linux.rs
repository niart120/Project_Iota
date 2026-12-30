//! 新着通知を保持し、空キューの確認から待機開始までの取りこぼしを防ぐ。
use std::{
    io,
    sync::{Condvar, Mutex},
    time::Duration,
};

pub(super) struct Wake {
    pending: Mutex<bool>,
    changed: Condvar,
}

impl Wake {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            pending: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    pub fn notify(&self) {
        *self.pending.lock().unwrap() = true;
        self.changed.notify_one();
    }

    pub fn wait_until(&self, deadline_us: Option<i64>) -> io::Result<()> {
        let mut pending = self.pending.lock().unwrap();
        if !*pending {
            // 最後の送信者が消えた場合も、1 秒以内にチャネル切断を再確認する。
            let us = deadline_us.map_or(1_000_000, |end| {
                end.saturating_sub(crate::now()).clamp(0, 1_000_000)
            });
            if us > 0 {
                (pending, _) = self
                    .changed
                    .wait_timeout(pending, Duration::from_micros(us as u64))
                    .unwrap();
            }
        }
        // 偽の起床も含め、送信前には worker が必ず時計を読み直す。
        *pending = false;
        Ok(())
    }
}
