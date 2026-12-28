use std::io;

use futures_util::{TryStreamExt, io::AsyncReadExt};
use reqwest::Client;
use serde_json::Value;
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};

use super::{Result, windows::now};

pub const NAMES: [&str; 4] = ["video0", "audio0", "video1", "audio1"];

pub struct Window {
    pub name: &'static str,
    pub end_s: u32,
    pub elapsed_us: i64,
    pub first: u64,
    pub last: u64,
    pub missed: u64,
    pub max_gap_us: i64,
    pub first_read_us: Vec<i64>,
    pub samples: Vec<i64>,
}

pub struct Streams {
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
        for name in NAMES {
            let kind = if name.starts_with("video") {
                "video"
            } else {
                "audio"
            };
            let generation = status[kind]["format"]["generation"]
                .as_str()
                .ok_or("接続世代がありません")?;
            let response = http
                .get(format!("{base}/api/v1/{kind}/stream"))
                .query(&[("generation", generation)])
                .send()
                .await?
                .error_for_status()?;
            let tx = tx.clone();
            let start = start.clone();
            workers.spawn(async move {
                read(response, name, seconds, start, tx)
                    .await
                    .map_err(|e| io::Error::other(format!("{name}: {e}")))
            });
        }
        let at = now();
        gate.send(at)?;
        Ok((Self { workers, windows }, at))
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
) -> io::Result<()> {
    let (size, stride) = if name.starts_with("video") {
        (1920 * 1080 * 3, 1)
    } else {
        (480 * 2 * 2, 2)
    };
    let mut buf = vec![0; size];
    let mut reader = response
        .bytes_stream()
        .map_err(io::Error::other)
        .into_async_read();
    let mut start = 0;
    let mut previous = 0;
    let mut last = None;
    let mut end_s = seconds.min(60);
    let mut first_read_us = Vec::with_capacity(6100);
    let mut samples = Vec::with_capacity(6100);
    let (mut first, mut missed, mut max_gap_us) = (0, 0, 0);
    loop {
        let n = reader.read(&mut buf).await?;
        let first_read = now();
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let received = if n == size {
            first_read
        } else {
            reader.read_exact(&mut buf[n..]).await?;
            now()
        };
        // 後続の接続を待つ間も読み続け、受信済みのデータを溜めない。
        if start == 0 {
            let at = *gate.borrow();
            if at == 0 || received < at {
                continue;
            }
            start = at;
            previous = at;
        }
        let (seq, stamp) = marker(&buf, stride);
        if stamp <= 0 || stamp > first_read || last.is_some_and(|n| seq <= n) {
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
        first_read_us.push(first_read - stamp);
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
                first_read_us,
            })
            .map_err(|e| io::Error::other(format!("区間記録に失敗: {e}")))?;
            if end_s == seconds {
                return Ok(());
            }
            end_s = end_s.saturating_add(60).min(seconds);
            first_read_us = Vec::with_capacity(6100);
            samples = Vec::with_capacity(6100);
            missed = 0;
            max_gap_us = 0;
        }
    }
}
