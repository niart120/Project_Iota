use std::{fs, io::Cursor, net::TcpListener, path::Path, process::Stdio, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Client;
use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};
#[cfg(windows)]
use zip::ZipArchive;

use crate::{Result, package, read_nonempty, server};

pub struct Candidate {
    pub dir: tempfile::TempDir,
    pub version: String,
    pub archive_hash: String,
    pub exe_hash: String,
}

pub async fn open(path: &Path) -> Result<Candidate> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .other_options(vec!["--locked".into()])
        .exec()?;
    let dir = tempfile::tempdir_in(&metadata.target_directory)?;
    let root = dir.path();
    let version = metadata
        .root_package()
        .ok_or("リポジトリ直下で実行してください")?
        .version
        .to_string();
    let archive_hash = unpack(path, root, &version)?;
    let exe = root.join(package::EXE);
    #[cfg(target_os = "linux")]
    crate::linux::check_glibc(&exe)?;
    let exe_hash = package::sha256(&read_nonempty(&exe)?);
    let output = timeout(
        Duration::from_secs(5),
        Command::new(exe)
            .current_dir(root)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !output.status.success()
        || String::from_utf8(output.stderr)?.trim() != format!("iota {version}")
    {
        return Err("実行ファイル のバージョンが一致しません".into());
    }

    Ok(Candidate {
        dir,
        version,
        archive_hash,
        exe_hash,
    })
}

#[tokio::main(flavor = "current_thread")]
pub async fn run(path: &Path) -> Result<()> {
    let Candidate {
        dir,
        version,
        archive_hash,
        exe_hash,
    } = open(path).await?;
    println!(
        "{}  SHA-256 {archive_hash}",
        package::filename(&version, package::TARGET)?
    );
    println!("{}  SHA-256 {exe_hash}", package::EXE);
    let root = dir.path();
    let limit = Duration::from_secs(20);
    let sample = Path::new("iota.example.toml");
    let config: toml::Table = fs::read_to_string(root.join(sample))?.parse()?;
    if ["input", "video", "audio"]
        .iter()
        .any(|k| config.contains_key(*k))
    {
        return Err("設定例に機器指定があるため検査を中止しました".into());
    }
    const DEFAULT_PORT: u16 = 10740;
    let sample_port = match config.get("port") {
        None => DEFAULT_PORT,
        Some(port) => u16::try_from(port.as_integer().ok_or("設定例のポートが不正です")?)?,
    };
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    for (file, port) in [(None, DEFAULT_PORT), (Some(sample), sample_port)] {
        server::run(
            root,
            file,
            port,
            limit,
            Stdio::inherit(),
            async |base, _| {
                let status = ready(&http, base).await?;
                for kind in ["input", "video", "audio"] {
                    if status[kind]["status"] != "disconnected" {
                        return Err(format!("{kind} が未接続ではありません").into());
                    }
                }
                Ok(())
            },
        )
        .await?;
        println!(
            "{}: 未接続・正常終了",
            file.unwrap_or(Path::new("設定なし")).display()
        );
    }

    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    fs::write(
        root.join("mock.toml"),
        format!(
            "port={port}\ninput='mock'\nvideo='mock'\naudio='mock'\nmock_width=320\nmock_height=180\n"
        ),
    )?;
    server::run(
        root,
        Some(Path::new("mock.toml")),
        port,
        limit,
        Stdio::inherit(),
        async |base, _| mock(&http, base).await,
    )
    .await?;
    dir.close()?;
    println!("模擬機器: 時計・静止画・音声・押下予約・全解除・正常終了");
    Ok(())
}

fn unpack(path: &Path, dir: &Path, version: &str) -> Result<String> {
    let name = package::filename(version, package::TARGET)?;
    if path.file_name().and_then(|n| n.to_str()) != Some(&name) {
        return Err(format!("対象の配布ファイルは {name} です").into());
    }
    let bytes = read_nonempty(path)?;
    let hash = package::sha256(&bytes);
    let checksum = fs::read_to_string(path.with_file_name(format!("{name}.sha256")))?;
    if checksum.trim_end() != format!("{hash}  {name}") {
        return Err("配布ファイルの SHA-256 またはファイル名が一致しません".into());
    }
    #[cfg(target_os = "linux")]
    crate::linux::unpack(&bytes, dir)?;
    #[cfg(windows)]
    {
        let mut zip = ZipArchive::new(Cursor::new(bytes))?;
        let extras = ["iota.exe", "README.md", "third-party/THIRD-PARTY.txt"];
        if zip.has_duplicate_names() || zip.len() != package::FILES.len() + extras.len() {
            return Err("ZIP の同梱ファイル数または重複を確認してください".into());
        }
        for file in package::FILES.iter().copied().chain(extras) {
            let entry = zip.by_name(file).map_err(|e| format!("{file}: {e}"))?;
            if !entry.is_file() || entry.size() == 0 {
                return Err(format!("不正または空の同梱ファイル: {file}").into());
            }
        }
        zip.extract(dir)?;
    }
    read_nonempty(&dir.join("third-party/THIRD-PARTY.txt"))?;
    read_nonempty(&dir.join("LICENSE"))?;
    Ok(hash)
}

pub async fn post(http: &Client, base: &str, path: &str) -> reqwest::Result<Value> {
    http.post(format!("{base}/api/v1/{path}"))
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

pub async fn ready(http: &Client, base: &str) -> Result<Value> {
    loop {
        match post(http, base, "status").await {
            Err(e) if e.is_connect() => sleep(Duration::from_millis(30)).await,
            result => return Ok(result?),
        }
    }
}

async fn receive(http: &Client, base: &str, kind: &str, format: &Value) -> Result<()> {
    let generation = format["generation"]
        .as_str()
        .ok_or("接続世代がありません")?;
    let mut response = http
        .get(format!("{base}/api/v1/{kind}/stream"))
        .query(&[("generation", generation)])
        .send()
        .await?;
    if kind == "video" {
        use futures_util::TryStreamExt;
        if response.status() == 503 {
            if serde_json::from_slice::<Value>(&response.bytes().await?)?["code"] != "device_error"
            {
                return Err("映像配信のエラーが不正です".into());
            }
            eprintln!("H.264 配信を開始できないため、映像の復号は未検証です");
            return Ok(());
        }
        if response.status() != 200
            || response
                .headers()
                .get("content-type")
                .is_none_or(|s| s != "video/mp4")
        {
            return Err("映像の配信形式が不正です".into());
        }
        let mut reader = response
            .bytes_stream()
            .map_err(std::io::Error::other)
            .into_async_read();
        let mut buf = Vec::new();
        for kind in [b"ftyp", b"moov", b"moof", b"mdat"] {
            crate::mp4::read_box(&mut reader, kind, &mut buf).await?;
            if kind == b"moof" {
                crate::mp4::marker(&buf)?;
            }
        }
        println!("映像配信: H.264 の初期化セグメントと 1 サンプルの断片を受信");
        return Ok(());
    }
    response.error_for_status_ref()?;
    let mut received = 0;
    while received < 480 * 2 * 2 {
        received += response
            .chunk()
            .await?
            .ok_or_else(|| format!("{kind} の配信が途中で終了しました"))?
            .len();
    }
    Ok(())
}

pub fn successful(result: CallToolResult) -> Result<CallToolResult> {
    if result.is_error == Some(true) {
        return Err(format!("MCP ツール実行失敗: {:?}", result.content).into());
    }
    Ok(result)
}

async fn mock(http: &Client, base: &str) -> Result<()> {
    let status = ready(http, base).await?;
    if status["input"]["target"]["device"] != "mock"
        || ["input", "video", "audio"]
            .iter()
            .any(|kind| status[kind]["status"] != "connected")
        || status["input"]["pending_commands"] != 0
        || status["input"]["state"]["buttons"] != json!([])
        || status["video"]["device"] != "mock"
        || status["audio"]["device"] != "mock"
    {
        return Err("模擬機器の接続を確認できません".into());
    }
    let clock = post(http, base, "clock").await?;
    let expected = if cfg!(windows) {
        "QPC"
    } else {
        "CLOCK_MONOTONIC"
    };
    if status["os"] != std::env::consts::OS || status["arch"] != std::env::consts::ARCH {
        return Err("実行対象の OS または CPU が一致しません".into());
    }
    if clock["clock"] != expected || !clock["now_us"].is_u64() {
        return Err("時計の応答が不正です".into());
    }
    let transport = StreamableHttpClientTransport::with_client(
        http.clone(),
        StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")),
    );
    let mut mcp = ().serve(transport).await?;
    let observe = successful(
        mcp.call_tool(CallToolRequestParams::new("observe").with_arguments(rmcp::object!({})))
            .await?,
    )?;
    let image = observe
        .content
        .first()
        .and_then(|c| c.as_image())
        .filter(|i| i.mime_type == "image/png")
        .ok_or("MCP の PNG 画像がありません")?;
    let mut png = png::Decoder::new(Cursor::new(STANDARD.decode(&image.data)?)).read_info()?;
    if png.info().size() != (320, 180) {
        return Err("静止画の寸法が一致しません".into());
    }
    let size = png.output_buffer_size().ok_or("PNG が大きすぎます")?;
    png.next_frame(&mut vec![0; size])?;

    let video = &status["video"]["format"];
    let audio = &status["audio"]["format"];
    if video["width"] != 320
        || video["height"] != 180
        || video["pixel_format"] != "bgr24"
        || video["codec"] != "h264"
        || video["bitrate_bps"] != 16_000_000
        || audio["sample"] != "s16le"
        || audio["rate"] != 48000
        || audio["channels"] != 2
    {
        return Err("模擬映像・音声の形式が一致しません".into());
    }
    receive(http, base, "video", video).await?;
    receive(http, base, "audio", audio).await?;

    let hold = rmcp::object!({"commands":[{"patch":{"press":["A"]},"hold_us":60_000_000}]});
    successful(
        mcp.call_tool(CallToolRequestParams::new("dispatch").with_arguments(hold))
            .await?,
    )?;
    timeout(Duration::from_secs(3), async {
        loop {
            let input = post(http, base, "input/status").await?;
            if input["state"]["buttons"] == json!(["A"]) && input["pending_commands"] == 1 {
                return reqwest::Result::Ok(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| "押下と解除予約を確認できません")??;
    let stop = successful(
        mcp.call_tool(CallToolRequestParams::new("stop").with_arguments(rmcp::object!({})))
            .await?,
    )?;
    let input = post(http, base, "input/status").await?;
    if stop.structured_content.ok_or("stop に結果がありません")?["cancelled"] != 1
        || input["pending_commands"] != 0
        || input["state"] != status["input"]["state"]
    {
        return Err("stop 後の全解除・予約消去を確認できません".into());
    }
    mcp.close().await?;
    Ok(())
}
