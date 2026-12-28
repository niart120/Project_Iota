mod notices;
mod package;

use std::{env, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "使い方: cargo xtask package [出力先ディレクトリ]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "package" => package::run(Path::new("dist")),
        [cmd, dir] if cmd == "package" && !dir.starts_with('-') => package::run(Path::new(dir)),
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
