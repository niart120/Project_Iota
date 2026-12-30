use crate::{Error, Result};
use std::thread;
use tokio::sync::watch;
// 機器の列挙は取得スレッドと独立。呼び出し元が全員離脱しても、
// OS から先行呼び出しが戻るまでは同じ系統に新しいスレッドを作らない。
pub(crate) struct Listing<T>(Option<watch::Receiver<Option<T>>>);

// 待機期限は呼び出しごとに計る。期限が来ても OS 呼び出しは共有し続ける。
pub(crate) async fn wait<T: Clone>(
    mut rx: watch::Receiver<Option<T>>,
    timeout_us: i64,
    log: &crate::Log,
) -> Result<T> {
    let ready = tokio::time::timeout(
        std::time::Duration::from_micros(timeout_us as u64),
        rx.wait_for(Option::is_some),
    )
    .await
    .map_err(|_| {
        Error::new(
            crate::Code::EnumerationTimeout,
            "機器の列挙がタイムアウトしました",
        )
    })?
    .map_err(|e| Error::internal(log, "機器の列挙結果を取得できませんでした", e))?;
    Ok(ready.as_ref().unwrap().clone())
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self(None)
    }
}
impl<T: Send + Sync + 'static> Listing<T> {
    #[cfg(test)]
    pub(crate) fn pending() -> (Self, watch::Sender<Option<T>>) {
        let (tx, rx) = watch::channel(None);
        (Self(Some(rx)), tx)
    }

    pub fn running(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|rx| !rx.is_closed() && rx.borrow().is_none())
    }

    pub fn subscribe(
        &mut self,
        run: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<watch::Receiver<Option<T>>> {
        if let Some(rx) = &self.0
            && !rx.is_closed()
        {
            return Ok(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        thread::Builder::new()
            .name("device-list".into())
            .spawn(move || {
                tx.send_replace(Some(run()));
            })?;
        self.0 = Some(rx.clone());
        Ok(rx)
    }
}

#[cfg(test)]
#[tokio::test]
async fn listing_coalesces_calls_even_after_first_caller_leaves() {
    let mut listing = Listing::default();
    let (release, wait) = std::sync::mpsc::channel();
    let first = listing
        .subscribe(move || {
            wait.recv().unwrap();
            vec!["first"]
        })
        .unwrap();
    drop(first);
    let mut second = listing.subscribe(Vec::new).unwrap();
    let mut third = listing.subscribe(Vec::new).unwrap();
    release.send(()).unwrap();
    for rx in [&mut second, &mut third] {
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().as_ref().unwrap()[0], "first");
    }
    assert!(second.changed().await.is_err());
    let mut next = listing.subscribe(Vec::new).unwrap();
    next.changed().await.unwrap();
    assert!(next.borrow().as_ref().unwrap().is_empty());
}
