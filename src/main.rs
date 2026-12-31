mod api;
mod clock;
mod config;
#[cfg(test)]
mod contract;
mod error;
mod ids;
mod input;
mod listing;
mod log;
mod mcp;
mod media;
mod observation;
mod operations;
mod shutdown;
mod socket;
use clock::now;
use config::Config;
use error::{Code, Error, Result};
use log::Log;
use shutdown::{Stage, Watchdog};
use std::{
    env,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

struct Server {
    closing: CancellationToken,
    c: Config,
    log: Arc<Log>,
    input: input::Input,
    media: media::Media,
}
type App = Arc<Server>;
fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (None, None, None) => None,
        (Some(a), None, None) if a == "--version" || a == "-V" => {
            eprintln!("iota {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        (Some(a), None, None) if a == "--help" || a == "-h" => {
            eprintln!(
                "IOTA — ゲーム I/O プロキシ\n使い方: iota.exe [--config FILE] | --help (-h) | --version (-V)"
            );
            return ExitCode::SUCCESS;
        }
        (Some(a), Some(p), None) if a == "--config" => Some(p.into()),
        _ => {
            eprintln!(
                "引数が不正です\n使い方: iota.exe [--config FILE] | --help (-h) | --version (-V)"
            );
            return ExitCode::FAILURE;
        }
    };
    let result = Config::load(path).and_then(|c| {
        let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
        let (watchdog, status) = runtime.block_on(run(c))?;
        watchdog.stage(Stage::Runtime);
        drop(runtime);
        watchdog.finish();
        Ok(status)
    });
    match result {
        Ok(status) => status,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(c: Config) -> std::result::Result<(Watchdog, ExitCode), String> {
    ids::instance();
    let signal = shutdown::signal().map_err(|e| e.to_string())?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", c.port))
        .await
        .map_err(|e| format!("port {}: {e}", c.port))?;
    let (log, writer) = Log::start(c.log.clone());
    let (s, input_worker) = server(c, log);
    s.log.info(format_args!("starting 127.0.0.1:{}", s.c.port));
    let abort_io = CancellationToken::new();
    let local = socket::Local {
        listener,
        limit: Duration::from_micros(s.c.timeout_us as u64),
        abort_io: abort_io.clone(),
    };
    let http = tokio::spawn(serve(local, s.clone()));
    Ok(supervise(s, input_worker, writer, http, abort_io, signal).await)
}

async fn supervise(
    s: App,
    input_worker: input::InputWorker,
    writer: std::thread::JoinHandle<()>,
    mut http: tokio::task::JoinHandle<std::io::Result<()>>,
    abort_io: CancellationToken,
    signal: impl Future<Output = ()>,
) -> (Watchdog, ExitCode) {
    let mut errors = vec![];
    let pending_http = tokio::select! {
        _ = signal => Some(http),
        result = &mut http => {
            let cause = match result {
                Ok(Ok(())) => "unexpected server exit".to_owned(),
                Ok(Err(e)) => format!("server: {e}"),
                Err(e) => format!("server task: {e}"),
            };
            s.log.error(&cause);
            errors.push(cause);
            None
        }
    };

    let deadline = Instant::now() + Duration::from_micros(s.c.shutdown_us as u64);
    let input = input_worker.begin_shutdown();
    s.closing.cancel();
    let watchdog = Watchdog::start(deadline);
    // 機器側で記録した原因は再発行しない。診断無効時やログ回収失敗時に備えて保持する。
    if let Err(e) = input.await {
        errors.push(e.detail);
    }

    watchdog.stage(Stage::Media);
    if let Err(e) = s.media.shutdown_all().await {
        errors.push(e.detail);
    }

    watchdog.stage(Stage::Requests);
    if let Some(http) = pending_http
        && let Err(e) = drain_http(http, &abort_io, deadline).await
    {
        let cause = format!("HTTP shutdown: {e}");
        s.log.error(&cause);
        errors.push(cause);
    }

    watchdog.stage(Stage::Logs);
    let mut fallback = s.c.log.level == log::Level::Off;
    s.log.info("shutdown");
    drop(s);
    if let Err(e) = log::finish(writer).await {
        fallback = true;
        errors.push(e);
    }

    if errors.is_empty() {
        return (watchdog, ExitCode::SUCCESS);
    }
    if fallback {
        let _ = log::write_stderr(&errors.join(", "));
    }
    (watchdog, ExitCode::FAILURE)
}

async fn drain_http(
    mut http: tokio::task::JoinHandle<std::io::Result<()>>,
    abort_io: &CancellationToken,
    deadline: Instant,
) -> std::result::Result<(), String> {
    // 機器解放後の残り時間の半分をログとランタイムに残す。
    // 受信途中のヘッダーや滞った応答はソケット側で中断し、Axum の終了まで待つ。
    let grace = deadline.saturating_duration_since(Instant::now()) / 2;
    let result = match tokio::time::timeout(grace, &mut http).await {
        Ok(result) => result,
        Err(_) => {
            abort_io.cancel();
            http.await
        }
    };
    result
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

async fn serve(listener: socket::Local, app: App) -> std::io::Result<()> {
    if app
        .closing
        .run_until_cancelled(connect(&app))
        .await
        .is_none()
    {
        return Ok(());
    }
    // 正常時は Axum が全接続を待つ。親タスクが先に落ちた場合も、
    // 受信途中の接続が App とログの送信元を保持し続けないようにする。
    let _abort_remaining = listener.abort_io.clone().drop_guard();
    let shutdown = app.closing.clone().cancelled_owned();
    axum::serve(listener, api::router(app))
        .with_graceful_shutdown(shutdown)
        .await
}

async fn connect(s: &Server) {
    // 接続時の機器異常は入力スレッド・取得元・途絶監視で記録する。
    // 起動時は API の呼び出し元がいないため、それ以外の拒否をここで報告する。
    if let Some(d) = &s.c.input
        && let Err(e) = s.input.connect(d.clone()).await
        && e.code != Code::DeviceError
    {
        s.log.error(format_args!("input: {}", e.detail))
    }
    s.media
        .connect_configured(
            s.c.video.as_deref(),
            s.c.audio.as_deref(),
            s.c.video_mode.clone(),
        )
        .await;
}

fn server(mut c: Config, log: Arc<Log>) -> (App, input::InputWorker) {
    // 解析・展開・状態照会で、予約が空のときに受理できる上限を共有する。
    c.max_commands = c.max_commands.min(c.max_pending);
    let (input, worker) =
        input::Input::start(c.max_commands, c.max_pending, c.history, log.clone());
    let app = Arc::new(Server {
        closing: CancellationToken::new(),
        input,
        media: media::Media::new(
            c.mock_width,
            c.mock_height,
            c.mock_fps,
            c.timeout_us,
            c.audio_buffer_us,
            c.video_stream,
            log.clone(),
        ),
        log,
        c,
    });
    (app, worker)
}
#[cfg(test)]
mod tests;
