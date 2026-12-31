#[cfg(target_os = "linux")]
mod linux;
mod mp4;
mod notices;
mod package;
mod server;
mod soak;
mod verify;

use std::{env, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "使い方: cargo xtask package [出力先ディレクトリ [--target TARGET]] / cargo xtask verify <配布ファイル> / cargo soak <配布ファイル> <新規出力先> <秒数> [--regression]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "package" => package::run(Path::new("dist"), package::TARGET),
        [cmd, dir] if cmd == "package" && !dir.starts_with('-') => {
            package::run(Path::new(dir), package::TARGET)
        }
        #[cfg(target_os = "linux")]
        [cmd, dir, option, target] if cmd == "package" && option == "--target" => {
            package::run(Path::new(dir), target)
        }
        [cmd, zip] if cmd == "verify" => verify::run(Path::new(zip)),
        [cmd, zip, dir, seconds, opts @ ..]
            if cmd == "soak" && (opts.is_empty() || opts == ["--regression"]) =>
        {
            let seconds = seconds
                .parse::<u32>()
                .ok()
                .filter(|s| *s > 0)
                .ok_or(USAGE)?;
            soak::run(Path::new(zip), Path::new(dir), seconds, !opts.is_empty())
        }
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn read_nonempty(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.trim_ascii().is_empty() {
        return Err(format!("ファイルが空です: {}", path.display()).into());
    }
    Ok(bytes)
}
