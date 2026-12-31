use std::io;

use futures_util::{TryStreamExt, io::AsyncReadExt};
use reqwest::Client;
use serde_json::Value;
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};

use super::{Result, now};
use crate::mp4;

pub const NAMES: [&str; 4] = ["video0", "audio0", "video1", "audio1"];

pub struct Window {
    pub name: &'static str,
    pub end_s: u32,
    pub elapsed_us: i64,
    pub first: u64,
    pub last: u64,
    pub missed: u64,
    pub max_gap_us: i64,
    pub samples: Vec<i64>,
}

pub struct Streams {
    pub startup_us: Vec<i64>,
    workers: JoinSet<io::Result<()>>,
    windows: mpsc::Receiver<Window>,
}

impl Streams {
    pub async fn start(
        http: &Client,
        base: &str,
        status: &Value,
        seconds: u32,
    ) -> Result<(Self, i64)> {
        let (gate, start) = watch::channel(0);
        let (tx, windows) = mpsc::channel(8);
        let mut workers = JoinSet::new();
        let mut startup_us = Vec::new();
        for name in NAMES {
            let kind = if name.starts_with("video") {
                "video"
            } else {
                "audio"
            };
            let generation = status[kind]["format"]["generation"]
                .as_str()
                .ok_or("接続世代がありません")?;
            let requested = now();
            let response = http
                .get(format!("{base}/api/v1/{kind}/stream"))
                .query(&[("generation", generation)])
                .send()
                .await?
                .error_for_status()?;
            let tx = tx.clone();
            let start = start.clone();
            let (ready, first) = tokio::sync::oneshot::channel();
            workers.spawn(async move {
                read(response, name, seconds, start, tx, ready)
                    .await
                    .map_err(|e| io::Error::other(format!("{name}: {e}")))
            });
            // エンコーダー起動と途中参加を分け、定常区間は全接続の受信後に始める。
            tokio::select! {
                Ok(at) = first => startup_us.push(at - requested),
                Some(worker) = workers.join_next() => {
                    worker??;
                    return Err("計測開始前に配信終了".into());
                }
            }
        }
        let at = now();
        gate.send(at)?;
        Ok((
            Self {
                workers,
                windows,
                startup_us,
            },
            at,
        ))
    }

    pub async fn collect(mut self, mut record: impl FnMut(Window) -> Result<()>) -> Result<()> {
        while !self.workers.is_empty() {
            tokio::select! {
                Some(row) = self.windows.recv() => record(row)?,
                Some(result) = self.workers.join_next() => result??,
            }
        }
        while let Ok(row) = self.windows.try_recv() {
            record(row)?;
        }
        Ok(())
    }
}

fn marker(buf: &[u8], stride: usize) -> (u64, i64) {
    let bits = buf
        .iter()
        .step_by(stride)
        .take(128)
        .enumerate()
        .fold(0u128, |v, (i, b)| v | (u128::from(b & 1) << i));
    (bits as u64, (bits >> 64) as i64)
}

async fn read(
    response: reqwest::Response,
    name: &'static str,
    seconds: u32,
    gate: watch::Receiver<i64>,
    tx: mpsc::Sender<Window>,
    ready: tokio::sync::oneshot::Sender<i64>,
) -> io::Result<()> {
    let mut ready = Some(ready);
    let mp4 = response
        .headers()
        .get("content-type")
        .is_some_and(|s| s == "video/mp4");
    if mp4 != name.starts_with("video") {
        return Err(io::Error::other("要求と配信形式が一致しません"));
    }
    let mut buf = vec![0; if mp4 { 0 } else { 480 * 2 * 2 }];
    let mut reader = response
        .bytes_stream()
        .map_err(io::Error::other)
        .into_async_read();
    let mut moof = Vec::new();
    if mp4 {
        mp4::read_box(&mut reader, b"ftyp", &mut buf).await?;
        mp4::read_box(&mut reader, b"moov", &mut buf).await?;
    }
    let mut start = 0;
    let mut previous = 0;
    let mut last = None;
    let mut end_s = seconds.min(60);
    let mut samples = Vec::with_capacity(6100);
    let (mut first, mut missed, mut max_gap_us) = (0, 0, 0);
    loop {
        if mp4 {
            mp4::read_box(&mut reader, b"moof", &mut moof).await?;
            mp4::read_box(&mut reader, b"mdat", &mut buf).await?;
        } else {
            reader.read_exact(&mut buf).await?;
        }
        let received = now();
        let (seq, stamp) = if mp4 {
            mp4::marker(&moof)?
        } else {
            marker(&buf, 2)
        };
        if let Some(tx) = ready.take() {
            let _ = tx.send(received);
        }
        // 後続の接続を待つ間も読み続け、受信済みのデータを溜めない。
        if start == 0 {
            let at = *gate.borrow();
            if at == 0 || received < at {
                continue;
            }
            start = at;
            previous = at;
        }
        if stamp <= 0 || stamp > received || last.is_some_and(|n| seq <= n) {
            return Err(io::Error::other(format!(
                "信号不正: seq={seq}, last={last:?}, stamp={stamp}, received={received}"
            )));
        }
        if let Some(n) = last {
            missed += seq - n - 1;
        }
        if samples.is_empty() {
            first = seq;
        }
        last = Some(seq);
        max_gap_us = max_gap_us.max(received - previous);
        previous = received;
        samples.push(received - stamp);
        let elapsed_us = received - start;
        if elapsed_us >= i64::from(end_s) * 1_000_000 {
            tx.try_send(Window {
                name,
                end_s,
                elapsed_us,
                first,
                last: seq,
                missed,
                max_gap_us,
                samples,
            })
            .map_err(|e| io::Error::other(format!("区間記録に失敗: {e}")))?;
            if end_s == seconds {
                return Ok(());
            }
            end_s = end_s.saturating_add(60).min(seconds);
            samples = Vec::with_capacity(6100);
            missed = 0;
            max_gap_us = 0;
        }
    }
}
