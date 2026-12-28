//! 記録スレッドが出力ファイルを所有し、終了印を作る前にすべて閉じる。
use super::{Errors, Event, Image, Item, Record, Settings};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Serialize)]
struct Line<'a> {
    utc: String,
    at_us: i64,
    data: &'a Record,
}

struct Writer {
    path: PathBuf,
    limit: u64,
    keep: Option<usize>,
    index: usize,
    size: u64,
    file: Option<File>,
}

impl Writer {
    fn new(dir: &Path, name: &str, limit: u64, keep: Option<usize>) -> Self {
        Self {
            path: dir.join(format!("{name}.jsonl")),
            limit,
            keep,
            index: 0,
            size: 0,
            file: None,
        }
    }

    fn write(&mut self, item: &Item, buf: &mut Vec<u8>) -> io::Result<()> {
        let line = Line {
            utc: item.time.format(&Rfc3339).map_err(io::Error::other)?,
            at_us: item.at,
            data: &item.record,
        };
        buf.clear();
        serde_json::to_writer(&mut *buf, &line)?;
        buf.push(b'\n');
        self.append(buf)
    }

    fn append(&mut self, line: &[u8]) -> io::Result<()> {
        if self.size > 0 && self.size + line.len() as u64 > self.limit {
            self.file.take();
            self.index += 1;
            let part = |n| self.path.with_extension(format!("{n}.jsonl"));
            fs::rename(&self.path, part(self.index))?;
            if let Some(k) = self.keep
                && self.index >= k
            {
                fs::remove_file(part(self.index + 1 - k))?
            }
            self.size = 0;
        }
        if self.file.is_none() {
            self.file = Some(File::create_new(&self.path)?)
        }
        self.file.as_mut().unwrap().write_all(line)?;
        self.size += line.len() as u64;
        Ok(())
    }
}

fn disposable(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".jsonl") else {
        return false;
    };
    let base = match stem.split_once('.') {
        None => stem,
        Some((base, part)) if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => return false,
    };
    matches!(base, "diagnostics" | "access")
}

pub(super) fn prune(root: &Path, keep: usize) -> io::Result<()> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(root)? {
        let e = entry?;
        let name = e.file_name();
        if let Some((stamp, pid)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("iota-"))
            .and_then(|s| s.split_once('-'))
            && let (Ok(stamp), Ok(pid)) = (stamp.parse::<u128>(), pid.parse::<u32>())
            && e.file_type()?.is_dir()
            && e.path().join(".finished").is_file()
        {
            runs.push((stamp, pid, e.path()))
        }
    }
    runs.sort();
    for (_, _, dir) in runs.into_iter().rev().skip(keep) {
        for file in fs::read_dir(dir)? {
            let f = file?;
            let n = f.file_name();
            let n = n.to_string_lossy();
            if disposable(&n)
                && f.file_type()?.is_file()
                && let Err(e) = fs::remove_file(f.path())
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn save(dir: &Path, id: u64, picture: Image) -> io::Result<()> {
    fs::create_dir_all(dir.join("images"))?;
    let mut file = File::create_new(dir.join(super::image_path(id)))?;
    match picture {
        Image::Png(data) => file.write_all(&data),
        Image::Raw(frame) => frame.write_png(file, png::Compression::Balanced),
    }
}

pub(super) fn run(c: &Settings, rx: mpsc::Receiver<Item>, errors: Arc<Mutex<Errors>>) {
    let dir = c.path.join(format!(
        "iota-{}-{}",
        OffsetDateTime::now_utc().unix_timestamp_nanos(),
        std::process::id()
    ));
    let Ok(first) = rx.recv() else { return };

    // stderr のパイプが詰まってもファイル保存や失敗状況の更新を止めない。
    let (console, lines) = mpsc::channel::<String>();
    let console_errors = errors.clone();
    let console_writer = thread::spawn(move || {
        for line in lines {
            if let Err(e) = super::write_stderr(&line) {
                console_errors
                    .lock()
                    .unwrap()
                    .insert("stderr".into(), e.to_string());
                break;
            }
        }
    });
    let fail = |key: &str, e: &io::Error| {
        errors.lock().unwrap().insert(key.into(), e.to_string());
        let _ = console.send(format!("{key}: {e}"));
    };
    let created = fs::create_dir_all(&c.path).and_then(|_| fs::create_dir(&dir));
    if let Err(e) = &created {
        for (key, enabled) in [
            ("diagnostics", c.level != super::Level::Off),
            ("access", c.access),
            ("events", c.request || c.execution || c.observation),
            ("images", c.images),
        ] {
            if enabled {
                fail(key, e);
            }
        }
    }

    let mut diag = Writer::new(&dir, "diagnostics", c.diagnostics_bytes, Some(c.files));
    let mut access = Writer::new(&dir, "access", c.access_bytes, Some(c.files));
    let mut events = Writer::new(&dir, "events", c.events_bytes, None);
    let mut buf = Vec::new();
    // 最後の送信元が消え、投入済みの記録をすべて処理すると終了する。
    for item in std::iter::once(first).chain(rx) {
        let (key, writer) = match item.record {
            Record::Image { id, picture } => {
                if errors.lock().unwrap().contains_key("images") {
                    continue;
                }
                if let Err(e) = save(&dir, id, picture) {
                    fail("images", &e);
                }
                continue;
            }
            Record::Diagnostic { level, ref message } => {
                let _ = console.send(format!("[{level}] {message}"));
                ("diagnostics", &mut diag)
            }
            Record::Event(Event::Access { .. }) => ("access", &mut access),
            Record::Event(_) => ("events", &mut events),
        };
        if errors.lock().unwrap().contains_key(key) {
            continue;
        }
        if let Err(e) = writer.write(&item, &mut buf) {
            fail(key, &e);
        }
    }
    drop((diag, access, events));
    if created.is_ok()
        && let Err(e) = File::create_new(dir.join(".finished")).and_then(|_| prune(&c.path, c.runs))
    {
        // 状態照会の終了後にしか発生しない。ほかの保存障害と同様、終了コードは変えない。
        let _ = console.send(format!("cleanup: {e}"));
    }
    drop(console);
    let _ = console_writer.join();
}
