mod stream;
mod windows;

use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::Write,
    net::TcpListener,
    path::Path,
    time::{Duration, SystemTime},
};

use crate::{Result, server, verify};
use reqwest::Client;
use rmcp::{
    Peer, RoleClient, ServiceExt,
    model::CallToolRequestParams,
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use stream::Streams;
use tokio::time::{sleep, timeout};
use windows::{Usage, now};

const WAIT: Duration = Duration::from_secs(10);

struct Trial<'a> {
    dir: &'a Path,
    seconds: u32,
    run: Value,
    inputs: Vec<Sample>,
}

#[tokio::main]
pub async fn run(zip: &Path, dir: &Path, seconds: u32) -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("測定には release ビルドの cargo soak を使用してください".into());
    }
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(dir)?;
    let candidate = verify::open(zip).await?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let config = dir.join("config.toml");
    fs::write(
        &config,
        format!(
            "port={port}\ninput='mock'\nvideo='mock'\naudio='mock'\n[log]\naccess=true\naccess_bytes=65536\nfiles=3\nruns=1\n"
        ),
    )?;
    let mut trial = Trial {
        dir,
        seconds,
        inputs: Vec::new(),
        run: json!({
            "seconds":seconds, "completed":false,"version":candidate.version,
            "zip_sha256":candidate.zip_hash, "exe_sha256":candidate.exe_hash,
            "os": windows::version(), "cpu": env::var("PROCESSOR_IDENTIFIER").ok(),
            "cores":std::thread::available_parallelism()?.get(),
            "unix_ms":SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_millis()
        }),
    };
    trial.save()?;
    let outcome = server::run(
        candidate.dir.path(),
        Some(&config.canonicalize()?),
        port,
        Duration::from_secs(u64::from(seconds) + 40),
        File::create_new(dir.join("stderr.txt"))?.into(),
        async |base, pid| {
            trial.run["pid"] = json!(pid);
            tokio::select! {
                result=trial.measure(base,pid)=>result,
                _=tokio::signal::ctrl_c()=>Err("Ctrl+C により中断しました".into()),
            }
        },
    )
    .await;
    trial.run["stopped_us"] = json!(now());
    trial.run["completed"] = json!(outcome.is_ok());
    if let Err(e) = &outcome {
        trial.run["error"] = json!(e.to_string());
    }
    trial.save()?;
    candidate.dir.close()?;
    outcome
}

fn client() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
}

fn check_mock(status: &Value) -> Result<()> {
    let video = &status["video"]["format"];
    let audio = &status["audio"]["format"];
    if status["input"]["target"]["device"] != "mock"
        || ["input", "video", "audio"]
            .into_iter()
            .any(|kind| status[kind]["status"] != "connected")
        || status["video"]["device"] != "mock"
        || status["audio"]["device"] != "mock"
        || video["width"] != 1920
        || video["height"] != 1080
        || video["fps"].as_f64() != Some(60.0)
        || video["pixel_format"] != "bgr24"
        || audio["rate"] != 48000
        || audio["channels"] != 2
        || audio["sample"] != "s16le"
    {
        return Err("模擬機器または配信形式が測定条件に一致しません".into());
    }
    Ok(())
}

impl Trial<'_> {
    fn save(&self) -> Result<()> {
        let tmp = self.dir.join("run.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&self.run)?)?;
        fs::rename(tmp, self.dir.join("run.json"))?;
        Ok(())
    }

    async fn measure(&mut self, base: &str, pid: u32) -> Result<()> {
        let process = windows::process(pid)?;
        let http = client().timeout(WAIT).build()?;
        let status = timeout(WAIT, verify::ready(&http, base)).await??;
        check_mock(&status)?;
        let video = &status["video"]["format"];
        self.run["video"] = video.clone();
        self.run["audio"] = status["audio"]["format"].clone();
        let transport = StreamableHttpClientTransport::with_client(
            http.clone(),
            StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")),
        );
        let mut mcp = timeout(WAIT, ().serve(transport)).await??;
        let mut progress = File::create_new(self.dir.join("progress.jsonl"))?;
        let mut input = File::create_new(self.dir.join("input.jsonl"))?;
        let streams = client().read_timeout(WAIT).build()?;
        let (streams, start) =
            timeout(WAIT, Streams::start(&streams, base, &status, self.seconds)).await??;
        self.run["start_us"] = json!(start);
        self.run["baseline"] = json!(windows::usage(&process)?);
        self.save()?;
        let dir = self.dir;
        let control = Control {
            http: &http,
            base,
            mcp: &mcp,
            process: &process,
            generation: &video["generation"],
        };
        let inputs = async {
            let mut requests = HashSet::new();
            let mut last_image = 0;
            let mut last_id = 0;
            for s in 0..self.seconds {
                let scheduled = start + i64::from(s) * 1_000_000;
                while let Ok(left) = u64::try_from(scheduled - now()) {
                    sleep(Duration::from_micros(left)).await;
                }
                let sample = timeout(WAIT, control.sample(s, scheduled)).await??;
                writeln!(input, "{}", serde_json::to_string(&sample)?)?;
                if !(1..=200_000).contains(&sample.margin_us)
                    || !requests.insert(sample.request_id.clone())
                    || sample.image_us <= last_image
                    || sample.observation_id <= last_id
                {
                    return Err(format!("第 {} 秒の予約または観測が不成立", s + 1).into());
                }
                last_image = sample.image_us;
                last_id = sample.observation_id;
                self.inputs.push(sample);
            }
            Result::Ok(())
        };
        tokio::try_join!(inputs,streams.collect(|row| {
            let bytes: Vec<_>=row.samples.iter().flat_map(|v|v.to_le_bytes()).collect();
            File::options().create(true).append(true).open(dir.join(format!("{}.i64",row.name)))?.write_all(&bytes)?;
            let record=json!({"name":row.name,"end_s":row.end_s,"elapsed_us":row.elapsed_us,"n":row.samples.len(),
                "first_seq":row.first,"last_seq":row.last,"missed":row.missed,"max_gap_us":row.max_gap_us});
            writeln!(progress,"{record}")?;
            println!("{record}");
            Ok(())
        }))?;
        self.run["end_us"] = json!(now());
        mcp.close().await?;
        let status = verify::post(&http, base, "status").await?;
        check_mock(&status)?;
        self.run["recording_errors"] = status["recording_errors"].clone();
        Ok(())
    }
}

struct Control<'a> {
    http: &'a Client,
    base: &'a str,
    mcp: &'a Peer<RoleClient>,
    process: &'a windows::Process,
    generation: &'a Value,
}

#[derive(serde::Serialize)]
struct Sample {
    s: u32,
    request_id: String,
    due_us: i64,
    margin_us: i64,
    sent_us: [i64; 2],
    delays: [i64; 2],
    observation_id: u64,
    image_us: i64,
    observe_us: i64,
    #[serde(flatten)]
    usage: Usage,
}

impl Control<'_> {
    async fn sample(&self, s: u32, scheduled: i64) -> Result<Sample> {
        let at = now();
        if !(scheduled..scheduled + 1_000_000).contains(&at) {
            return Err(format!("第 {} 秒の予約周期を逸脱しました", s + 1).into());
        }
        let due_us = at + 200_000;
        let req: Value = self
            .http
            .post(format!("{}/api/v1/input/dispatch", self.base))
            .json(&json!({"commands":[{"at_us":due_us,"patch":{"press":["A"]},"hold_us":50000}]}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let margin_us = due_us - now();
        let id = req["request_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("予約 ID がありません")?;
        if req["start_us"] != due_us {
            return Err("予約開始時刻が不一致です".into());
        }
        let start = now();
        let observed = verify::successful(
            self.mcp
                .call_tool(CallToolRequestParams::new("observe").with_arguments(rmcp::object!({})))
                .await?,
        )?;
        let end = now();
        let meta = observed.meta.ok_or("観測メタデータがありません")?;
        let image = &meta.0.get("captures").ok_or("観測結果がありません")?[0]["image"];
        let observation_id = image["observation_id"]
            .as_u64()
            .ok_or("観測 ID がありません")?;
        let image_us = image["at_us"]
            .as_i64()
            .ok_or("画像の取得時刻がありません")?;
        if observed
            .content
            .first()
            .and_then(|c| c.as_image())
            .is_none()
            || &image["generation"] != self.generation
            || image_us > end
        {
            return Err("観測画像が不正です".into());
        }
        let report: Value = self
            .http
            .post(format!("{}/api/v1/input/poll", self.base))
            .json(&json!({"request_id":id,"wait_us":2_000_000}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let sent_us: [i64; 2] = serde_json::from_value(report["sent_us"].clone())?;
        if report["request_id"] != id
            || report["status"] != "completed"
            || report["sent"] != 2
            || sent_us[0] <= 0
            || sent_us[0] > sent_us[1]
            || sent_us[1] > now()
        {
            return Err(format!("予約 {id} の送信結果が不正です: {report}").into());
        }
        Ok(Sample {
            s,
            request_id: id.into(),
            due_us,
            margin_us,
            sent_us,
            delays: [sent_us[0] - due_us, sent_us[1] - due_us - 50_000],
            observation_id,
            image_us,
            observe_us: end - start,
            usage: windows::usage(self.process)?,
        })
    }
}
