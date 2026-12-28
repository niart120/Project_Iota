use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::{Cursor, Write},
    path::{self, Path, PathBuf},
    process::{Command, Stdio},
};

use cargo_metadata::{Message, MetadataCommand, PackageId};
use sha2::{Digest, Sha256};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{Result, notices, read_nonempty};

const TARGET: &str = "x86_64-pc-windows-msvc";
pub const FILES: &[&str] = &[
    "LICENSE",
    "iota.example.toml",
    "docs/settings.md",
    "docs/client.md",
    "docs/input.md",
    "docs/media.md",
    "docs/windows.md",
    "docs/openapi.json",
    "docs/mcp-tools.json",
];

pub fn run(dir: &Path) -> Result<()> {
    let metadata = MetadataCommand::new()
        .other_options(vec![
            "--locked".into(),
            "--filter-platform".into(),
            TARGET.into(),
        ])
        .exec()?;
    let root = metadata
        .root_package()
        .filter(|p| p.name.as_str() == "iota-gameio")
        .ok_or("リポジトリ直下で実行してください")?;
    let name = format!("iota-v{}-windows-x64.zip", root.version);
    let out = dir.join(&name);
    let checksum = dir.join(format!("{name}.sha256"));
    for path in [&out, &checksum] {
        if path.try_exists()? {
            return Err(format!(
                "{} は既にあります。別の出力先を指定してください",
                path.display()
            )
            .into());
        }
    }
    let paths = build_paths()?;
    let (exe, built) = build(&root.id, &paths)?;
    let third_party = notices::collect(&metadata, built)?;
    let binary = read_nonempty(&exe)?;
    check_paths(&binary, &paths)?;
    let zip = archive(&binary, &third_party)?;
    let digest = sha256(&zip);
    fs::create_dir_all(dir)?;
    write_new(&out, &zip)?;
    if let Err(e) = write_new(&checksum, format!("{digest}  {name}\n").as_bytes()) {
        fs::remove_file(&out)?;
        return Err(e);
    }
    println!("{}  SHA-256 {}", exe.display(), sha256(&binary));
    println!("{}  SHA-256 {digest}", out.display());
    Ok(())
}

fn build_paths() -> Result<Vec<(PathBuf, &'static str)>> {
    let mut paths = vec![
        (
            env::home_dir().ok_or("ホームディレクトリが不明です")?,
            "/home",
        ),
        (env::current_dir()?, "/iota"),
    ];
    for (key, to) in [("CARGO_HOME", "/cargo"), ("RUSTUP_HOME", "/rustup")] {
        if let Some(dir) = env::var_os(key) {
            paths.push((path::absolute(dir)?, to));
        }
    }
    Ok(paths)
}

fn build(root: &PackageId, paths: &[(PathBuf, &str)]) -> Result<(PathBuf, HashSet<PackageId>)> {
    // 環境変数による上書きを避け、.cargo/config.toml の静的 CRT 設定に追記する。
    let flags = toml::Value::Array(
        paths
            .iter()
            .map(|(from, to)| {
                toml::Value::String(format!("--remap-path-prefix={}={to}", from.display()))
            })
            .collect(),
    );
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "iota-gameio",
            "--bin",
            "iota",
            "--target",
            TARGET,
            "--message-format=json-render-diagnostics",
            "--config",
        ])
        .arg(format!("target.{TARGET}.rustflags={flags}"))
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(format!("製品ビルドが失敗しました ({})", output.status).into());
    }
    let mut exe = None;
    let mut built = HashSet::new();
    for message in Message::parse_stream(output.stdout.as_slice()) {
        match message? {
            Message::CompilerArtifact(a) if &a.package_id != root => {
                built.insert(a.package_id);
            }
            Message::CompilerArtifact(a) if a.target.name == "iota" => {
                exe = a.executable;
            }
            Message::TextLine(line) => {
                return Err(format!("Cargo の出力を解析できません: {line}").into());
            }
            _ => {}
        }
    }
    Ok((
        exe.ok_or("iota.exe が生成されませんでした")?
            .into_std_path_buf(),
        built,
    ))
}

// リンカーなどが埋め込むパスは rustc の置換対象外。
fn check_paths(binary: &[u8], paths: &[(PathBuf, &str)]) -> Result<()> {
    let lower = binary.to_ascii_lowercase();
    for (path, _) in paths {
        let path = path.to_str().ok_or("ビルドパスが UTF-8 で表現できません")?;
        for name in [path.to_owned(), path.replace('\\', "/")] {
            let wide: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            for bytes in [name.as_bytes(), &wide] {
                let needle = bytes.to_ascii_lowercase();
                if lower.windows(needle.len()).any(|w| w == needle) {
                    return Err(format!("iota.exe にビルド環境のパスが残っています: {path}").into());
                }
            }
        }
    }
    Ok(())
}

fn archive(binary: &[u8], third_party: &[u8]) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("iota.exe", options)?;
    writer.write_all(binary)?;
    writer.start_file("README.md", options)?;
    writer.write_all(&read_nonempty(Path::new("README.dist.md"))?)?;
    for &file in FILES {
        writer.start_file(file, options)?;
        writer.write_all(&read_nonempty(Path::new(file))?)?;
    }
    writer.start_file("third-party/THIRD-PARTY.txt", options)?;
    writer.write_all(third_party)?;
    let bytes = writer.finish()?.into_inner();
    // 各エントリを最後まで読み、zip クレートの CRC 検査を通す。
    let mut archive = ZipArchive::new(Cursor::new(&bytes))?;
    for i in 0..archive.len() {
        std::io::copy(&mut archive.by_index(i)?, &mut std::io::sink())?;
    }
    Ok(bytes)
}

pub fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create_new(path)?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        fs::remove_file(path)?;
        return Err(e.into());
    }
    Ok(())
}
