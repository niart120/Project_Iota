//! ランタイムの破棄やドライバー呼び出しが戻らない場合も、終了期限を監視する。
use std::{
    io::{self, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

// 起動時の機器接続より先に両方の通知を登録する。
#[cfg(target_os = "linux")]
pub fn signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(windows)]
pub fn signal() -> io::Result<impl Future<Output = ()>> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    let mut brk = tokio::signal::windows::ctrl_break()?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = brk.recv() => {}
        }
    })
}

#[derive(Debug)]
pub enum Stage {
    Input,
    Media,
    Requests,
    Logs,
    Runtime,
}

pub struct Watchdog {
    deadline: Instant,
    tx: mpsc::Sender<Option<Stage>>,
    worker: thread::JoinHandle<()>,
}

impl Watchdog {
    pub fn start(deadline: Instant) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut stage = Stage::Input;
            loop {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Some(next)) => stage = next,
                    Ok(None) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => timeout(stage),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self {
            deadline,
            tx,
            worker,
        }
    }

    pub fn stage(&self, stage: Stage) {
        let _ = self.tx.send(Some(stage));
    }

    pub fn finish(self) {
        // 監視側がまだ起動していなくても、期限後の完了は成功扱いにしない。
        if Instant::now() < self.deadline {
            let _ = self.tx.send(None);
        }
        self.worker.join().expect("shutdown watchdog");
    }
}

fn timeout(stage: Stage) -> ! {
    // stderr が詰まっていても、報告のために無期限に待たない。
    let (sent, receipt) = mpsc::channel();
    let _ = thread::Builder::new().spawn(move || {
        let _ = writeln!(io::stderr(), "shutdown timeout: {stage:?}");
        let _ = sent.send(());
    });
    let _ = receipt.recv_timeout(Duration::from_millis(5));
    std::process::exit(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_covers_runtime_drop() {
        const CHILD: &str = "IOTA_TEST_BLOCK_RUNTIME_DROP";
        if std::env::var_os(CHILD).is_some() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let (entered, started) = mpsc::channel();
            runtime.spawn_blocking(move || {
                entered.send(()).unwrap();
                thread::sleep(Duration::from_secs(3));
            });
            started.recv().unwrap();
            let watchdog = Watchdog::start(Instant::now() + Duration::from_millis(100));
            watchdog.stage(Stage::Runtime);
            drop(runtime);
            panic!("runtime drop was not interrupted");
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shutdown::tests::deadline_covers_runtime_drop"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Runtime"));
    }
}
