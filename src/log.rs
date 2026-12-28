//! 各機能が確定した事実を、記録が有効なときだけキューへ渡す。
#[cfg(test)]
mod tests;
mod writer;

use crate::{
    config::Settings,
    input::{Receipt, Request, State},
    media::Image,
    now,
    observation::Metadata,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Display,
    io,
    sync::{Arc, Mutex, mpsc},
    thread,
};
use time::OffsetDateTime;

pub type Errors = BTreeMap<String, String>;

// 発行側で Arc<Log> を共有する。記録スレッド自身は送信元を保持しない。
pub struct Log {
    settings: Settings,
    tx: mpsc::Sender<Item>,
    errors: Arc<Mutex<Errors>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ObservationRecord {
    Captured {
        #[serde(flatten)]
        meta: Metadata,
        #[serde(skip_serializing_if = "Option::is_none")]
        image: Option<String>,
    },
    Failed {
        observation_id: u64,
        request_id: Option<String>,
        requested_us: i64,
        error: String,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum ExecutionSource {
    Scheduled {
        #[serde(rename = "request_id", serialize_with = "crate::ids::serialize")]
        id: u64,
        index: usize,
        scheduled_us: i64,
    },
    Neutral {
        reason: crate::input::NeutralReason,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
enum Event {
    Access {
        requested_us: i64,
        path: String,
        status: u16,
        elapsed_us: i64,
    },
    Observation(ObservationRecord),
    Request {
        #[serde(rename = "request_id", serialize_with = "crate::ids::serialize")]
        id: u64,
        accepted_us: i64,
        start_us: i64,
        device: String,
        args: Request,
    },
    Execution {
        #[serde(flatten)]
        source: ExecutionSource,
        sent_us: i64,
        state: State,
        error: Option<String>,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum Record {
    Event(Event),
    Diagnostic {
        level: Level,
        message: String,
    },
    #[serde(skip)]
    Image {
        id: u64,
        picture: Image,
    },
}

struct Item {
    at: i64,
    time: OffsetDateTime,
    record: Record,
}

fn image_path(id: u64) -> String {
    format!("images/{id}.png")
}

// 設定したレベルまでを宣言順に出力する。Off は設定専用。
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    Off,
    Error,
    Warn,
    Info,
}

impl Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
        })
    }
}

// 機器名や不正な引数名に含まれる改行・端末制御文字はコンソールだけで除く。
pub fn write_stderr(message: &str) -> io::Result<()> {
    use io::Write;
    let line = message.replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
        " ",
    );
    writeln!(io::stderr(), "{line}")
}

// 最後の送信元を手放してから呼ぶ。同期の join で Tokio の実行スレッドを塞がない。
pub async fn finish(writer: thread::JoinHandle<()>) -> Result<(), String> {
    match tokio::task::spawn_blocking(move || writer.join()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("log thread failed".into()),
        Err(e) => Err(format!("log thread join: {e}")),
    }
}

impl Log {
    pub fn start(settings: Settings) -> (Arc<Self>, thread::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel();
        let errors = Arc::new(Mutex::new(Errors::new()));
        let log = Arc::new(Self {
            settings: settings.clone(),
            tx,
            errors: errors.clone(),
        });
        let join = thread::spawn(move || writer::run(&settings, rx, errors));
        (log, join)
    }

    pub fn status(&self) -> Errors {
        self.errors.lock().unwrap().clone()
    }

    fn send(&self, record: Record) {
        let _ = self.tx.send(Item {
            at: now(),
            time: OffsetDateTime::now_utc(),
            record,
        });
    }

    pub fn info(&self, message: impl Display) {
        self.diag(Level::Info, message);
    }

    pub fn warn(&self, message: impl Display) {
        self.diag(Level::Warn, message);
    }

    pub fn error(&self, message: impl Display) {
        self.diag(Level::Error, message);
    }

    // HTTP と MCP のどちらでも同じ Problem コードには同じレベルを使う。
    pub fn api_error(&self, operation: impl Display, code: &str, detail: &str) {
        let level = match code {
            "frame_not_ready" | "no_frame" | "format_changed" | "request_not_found"
            | "cancelled" | "shutting_down" => Level::Info,
            "internal" => Level::Error,
            _ => Level::Warn,
        };
        self.diag(level, format_args!("{operation} {code}: {detail}"));
    }

    fn diag(&self, level: Level, message: impl Display) {
        if level <= self.settings.level {
            self.send(Record::Diagnostic {
                level,
                message: message.to_string(),
            })
        }
    }

    // plan が命令を消費する前に原形を確保し、受理が確定するまで送らない。
    pub fn request_args(&self, args: &Request) -> Option<Request> {
        self.settings.request.then(|| args.clone())
    }

    pub fn accepted(&self, receipt: &Receipt, accepted_us: i64, device: &str, args: Request) {
        self.send(Record::Event(Event::Request {
            id: receipt.request_id,
            accepted_us,
            start_us: receipt.start_us,
            device: device.to_owned(),
            args,
        }));
    }

    pub fn executed(
        &self,
        source: ExecutionSource,
        sent_us: i64,
        state: &State,
        result: &io::Result<()>,
    ) {
        if self.settings.execution {
            self.send(Record::Event(Event::Execution {
                source,
                sent_us,
                state: state.clone(),
                error: result.as_ref().err().map(ToString::to_string),
            }));
        }
    }

    pub fn access(&self, requested_us: i64, path: &str, status: u16) {
        if self.settings.access {
            self.send(Record::Event(Event::Access {
                requested_us,
                elapsed_us: now() - requested_us,
                path: path.to_owned(),
                status,
            }));
        }
    }

    pub fn observation_failed(
        &self,
        observation_id: u64,
        request_id: Option<&str>,
        requested_us: i64,
        code: crate::Code,
    ) {
        if self.settings.observation {
            self.send(Record::Event(Event::Observation(
                ObservationRecord::Failed {
                    observation_id,
                    request_id: request_id.map(str::to_owned),
                    requested_us,
                    error: code.to_string(),
                },
            )));
        }
    }

    pub fn picture(&self, meta: &Metadata, image: &Image) {
        let id = meta.observation_id;
        if self.settings.images {
            self.send(Record::Image {
                id,
                picture: image.clone(),
            })
        }
        if self.settings.observation {
            self.send(Record::Event(Event::Observation(
                ObservationRecord::Captured {
                    meta: meta.clone(),
                    image: self.settings.images.then(|| image_path(id)),
                },
            )));
        }
    }
}
