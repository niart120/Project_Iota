use super::*;
use futures_util::StreamExt;

// 圧縮器だけを置き換える。HTTP の送信停滞試験では大きな断片をそのまま送る。
#[derive(Debug)]
pub(super) enum Mock {
    Pass,
    Fail,
}

impl Hub {
    pub(in crate::media) fn mock_encoder(&self) {
        self.mock.set(Mock::Pass).unwrap();
    }
    pub(in crate::media) fn fail_encoder(&self) {
        self.mock.set(Mock::Fail).unwrap();
    }
}
impl Mock {
    pub(super) fn start(&self, track: Arc<Track>, tx: broadcast::Sender<Fragment>) {
        if matches!(self, Self::Fail) {
            return;
        }
        tokio::spawn(async move {
            let mut change = track.changed.subscribe();
            let mut cursor = 0;
            while !track.closed() {
                if let Some((seq, frame)) = track.latest_video(cursor) {
                    cursor = seq;
                    let _ = tx.send(Fragment {
                        init: Bytes::from_static(b"init"),
                        key: true,
                        bytes: frame.bgr,
                    });
                }
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = change.changed() => (),
                }
            }
        });
    }
}

#[tokio::test]
async fn join_and_lag_resume_at_keys_with_a_single_init() {
    let (tx, rx) = broadcast::channel(2);
    let send = |n, key| {
        tx.send(Fragment {
            init: Bytes::from_static(b"init"),
            key,
            bytes: Bytes::from(vec![n]),
        })
        .unwrap();
    };
    send(1, false);
    send(2, true);
    let mut body = Box::pin(start(rx, Duration::from_secs(1)).await.unwrap());
    assert_eq!(body.next().await.unwrap().unwrap(), "init");
    assert_eq!(body.next().await.unwrap().unwrap()[0], 2);
    for i in 3..=6 {
        send(i, i == 6);
    }
    assert_eq!(body.next().await.unwrap().unwrap()[0], 6);
    drop(body);
    assert_eq!(tx.receiver_count(), 0);
}

#[test]
fn joining_needs_a_live_subscriber_even_if_the_sender_is_still_alive() {
    let (tx, first) = broadcast::channel(4);
    let second = join(tx.clone()).unwrap();
    drop(first);
    assert_eq!(tx.receiver_count(), 1);
    let candidate = tx.downgrade().upgrade().unwrap();
    drop(second);
    assert!(join(candidate).is_none());
    assert_eq!(tx.receiver_count(), 0);
}
