//! 呼び出し側は操作を依頼して返信を待つ。専用スレッドだけが Scheduler を操作する。
use super::{
    Cancelled, InputStatus, Port, Reason, ReasonCode, Receipt, Report, Request, Scheduler, Target,
    closed,
    device::{self, Protocol},
    invalid,
    wait::Wake,
};
use crate::{Error, Log, Result, now};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

type Task = Box<dyn FnOnce(&mut Scheduler) + Send>;

struct Control {
    closing: AtomicBool,
    wake: Wake,
}

/// 起動側だけが保持し、終了依頼で消費する。
pub struct InputWorker {
    control: Arc<Control>,
    done: oneshot::Receiver<Result<Cancelled>>,
}

impl InputWorker {
    // 完了待ちを破棄しても、入力の全解除と切断は続行する。
    pub fn begin_shutdown(self) -> impl Future<Output = Result<Cancelled>> {
        self.control.closing.store(true, Ordering::Release);
        self.control.wake.notify();
        async move { self.done.await.map_err(|_| closed())? }
    }
}

pub struct Input {
    max_commands: usize,
    tx: mpsc::Sender<Task>,
    control: Arc<Control>,
    listing: Mutex<crate::listing::Listing<Result<Vec<Port>>>>,
}
impl Input {
    pub fn start(
        max_commands: usize,
        max_pending: usize,
        history: usize,
        log: Arc<Log>,
    ) -> (Self, InputWorker) {
        let (tx, rx) = mpsc::channel();
        let (finished, done) = oneshot::channel();
        let control = Arc::new(Control {
            closing: AtomicBool::new(false),
            wake: Wake::new().expect("input wait handles"),
        });
        let worker_control = control.clone();
        std::thread::Builder::new()
            .name("input".into())
            .spawn(move || {
                scopeguard::defer_on_unwind! { log.error("入力スレッドが異常終了しました") }
                let scheduler = Scheduler::new(max_pending, history, log.clone());
                let result = run(scheduler, rx, &worker_control);
                let _ = finished.send(result);
            })
            .expect("input thread");
        let input = Self {
            max_commands,
            tx,
            control: control.clone(),
            listing: Default::default(),
        };
        (input, InputWorker { control, done })
    }

    pub(super) async fn execute<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Scheduler) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let unavailable = || {
            if self.control.closing.load(Ordering::Acquire) {
                Error::shutting_down()
            } else {
                closed()
            }
        };
        if self.control.closing.load(Ordering::Acquire) {
            return Err(Error::shutting_down());
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |scheduler| {
                let _ = tx.send(f(scheduler));
            }))
            .map_err(|_| unavailable())?;
        self.control.wake.notify();
        rx.await.map_err(|_| unavailable())?
    }

    pub async fn submit(&self, request: Request) -> Result<(Receipt, oneshot::Receiver<Report>)> {
        let request = request.prepare(self.max_commands)?;
        let (tx, rx) = oneshot::channel();
        let receipt = self.execute(move |s| s.schedule(request, Some(tx))).await?;
        Ok((receipt, rx))
    }

    pub async fn dispatch(&self, request: Request) -> Result<Receipt> {
        let request = request.prepare(self.max_commands)?;
        self.execute(move |s| s.schedule(request, None)).await
    }

    pub async fn poll(&self, id: u64, wait_us: i64) -> Result<Report> {
        if id == 0 {
            return Err(invalid("id は 1 以上で指定してください").at("/id"));
        }
        if wait_us < 0 {
            return Err(invalid("wait_us は 0 以上で指定してください").at("/wait_us"));
        }
        let mut rx = self.execute(move |s| s.result(id)).await?;
        if wait_us > 0 {
            let _ = tokio::time::timeout(
                Duration::from_micros(wait_us as u64),
                rx.wait_for(|r| r.status.finished()),
            )
            .await;
        }
        // 待機中に保持件数から外れても、この照会の受信側は終了結果を読める。
        Ok(rx.borrow().clone())
    }

    pub async fn cancel(&self, id: u64) -> Result<Report> {
        if id == 0 {
            return Err(invalid("id は 1 以上で指定してください").at("/id"));
        }
        let rx = self.execute(move |s| s.cancel(id)).await?;
        Ok(rx.borrow().clone())
    }

    pub async fn cancel_all(&self) -> Result<Cancelled> {
        self.execute(|s| {
            Ok(s.clear(&Reason::new(
                ReasonCode::CancelAll,
                "全要求の予約を取り消しました",
            )))
        })
        .await
    }

    pub async fn stop(&self) -> Result<Cancelled> {
        self.execute(|s| {
            s.stop(&Reason::new(
                ReasonCode::Stop,
                "全入力を解除し、全予約を取り消しました",
            ))
        })
        .await
    }

    pub async fn list(&self, timeout_us: i64, log: &Log) -> Result<Vec<Port>> {
        let subscription = self.listing.lock().unwrap().subscribe(device::list);
        let rx = subscription
            .map_err(|e| Error::internal(log, "入力機器の列挙を開始できませんでした", e))?;
        crate::listing::wait(rx, timeout_us, log).await?
    }

    pub async fn status(&self) -> Result<InputStatus> {
        self.execute(|s| Ok(s.status())).await
    }

    pub async fn connect(&self, target: Target) -> Result<InputStatus> {
        self.execute(move |s| s.connect(&target)).await
    }

    pub async fn disconnect(&self) -> Result<InputStatus> {
        self.execute(Scheduler::disconnect).await
    }
}

fn run(
    mut scheduler: Scheduler,
    requests: mpsc::Receiver<Task>,
    control: &Control,
) -> Result<Cancelled> {
    const CHECK_INTERVAL_US: i64 = 250_000;
    let mut check_at = now();
    let outcome = loop {
        if control.closing.load(Ordering::Acquire) {
            break Ok(());
        }

        // 通常要求と期限到来済みの命令を 1 件ずつ扱い、双方の滞留を防ぐ。
        let idle = match requests.try_recv() {
            Ok(task) => {
                task(&mut scheduler);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => break Ok(()),
        };

        // 通常要求の処理中に終了が届いたら、次の送信や生存確認に進まない。
        if control.closing.load(Ordering::Acquire) {
            break Ok(());
        }
        let mut deadline = scheduler.next_due();
        let t = now();
        if deadline.is_some_and(|at| at <= t) {
            scheduler.send_next();
            continue;
        }

        if let Some(device) = &scheduler.device
            && device.protocol != Protocol::Mock
        {
            if check_at <= t {
                check_at = t + CHECK_INTERVAL_US;
                if let Err(e) = device.check() {
                    scheduler.fault(Reason::new(ReasonCode::DeviceLost, e.to_string()));
                }
                continue;
            }
            deadline = Some(deadline.map_or(check_at, |at| at.min(check_at)));
        }

        // 1 回の起床通知に複数の要求がまとまるので、空を確認した周だけ待つ。
        if idle && let Err(e) = control.wake.wait_until(deadline) {
            break Err(Error::internal(
                &scheduler.log,
                "入力処理の待機に失敗しました",
                e,
            ));
        }
    };
    let result = scheduler.stop(&Reason::new(
        ReasonCode::Shutdown,
        "サーバーの終了処理により取り消しました",
    ));
    outcome.and(result)
}

#[tokio::test]
async fn dropping_mcp_list_releases_only_its_waiter() {
    let (app, router, worker) = crate::tests::fixture();
    let (listing, tx) = crate::listing::Listing::pending();
    *app.input.listing.lock().unwrap() = listing;
    let request = tokio::spawn(async move {
        crate::tests::tool(&router, "list_devices", serde_json::json!({"kind":"input"})).await
    });
    // OS 側の完了を通知せず、列挙を共有する待機者の増減を確認する。
    let tx = &tx;
    let wait_for_readers = |count| async move {
        tokio::time::timeout(Duration::from_secs(2), async {
            while tx.receiver_count() != count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    };
    wait_for_readers(2).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    wait_for_readers(1).await;
    tx.send(Some(Ok(vec![]))).unwrap();
    assert!(app.input.list(100_000, &app.log).await.unwrap().is_empty());
    worker.begin_shutdown().await.unwrap();
}

#[tokio::test]
async fn blocked_port_enumeration_times_out_for_http_and_mcp_without_restarting() {
    use crate::tests::{request, tool};
    use serde_json::json;
    let mut c = crate::Config {
        timeout_us: 10_000,
        ..Default::default()
    };
    c.log.level = crate::log::Level::Off;
    let (log, writer) = Log::start(c.log.clone());
    let (app, worker) = crate::server(c, log);
    let router = crate::api::router(app.clone());
    let (resume, wait) = mpsc::channel();
    let mut listing = app
        .input
        .listing
        .lock()
        .unwrap()
        .subscribe(move || {
            let _ = wait.recv();
            Ok(Vec::new())
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        let http = request(&router, "POST", "/api/v1/input/list", "{}", 503).await;
        assert_eq!(http["code"], "enumeration_timeout");
        let mcp = tool(&router, "list_devices", json!({"kind":"input"})).await;
        assert_eq!(mcp["isError"], true);
        let problem: serde_json::Value =
            serde_json::from_str(mcp["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(problem, http);
    })
    .await
    .unwrap();
    assert!(!listing.is_closed());
    resume.send(()).unwrap();
    listing.changed().await.unwrap();
    worker.begin_shutdown().await.unwrap();
    drop((router, app));
    crate::log::finish(writer).await.unwrap();
}
