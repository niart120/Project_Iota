use std::{collections::HashSet, fs, io::Write};

use cargo_metadata::{Metadata, Package, PackageId};

use crate::{Result, read_nonempty};

pub fn collect(metadata: &Metadata, mut built: HashSet<PackageId>) -> Result<Vec<u8>> {
    let lock: toml::Table = fs::read_to_string("Cargo.lock")?.parse()?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or("Cargo.lock に package がありません")?;
    let mut output = Vec::new();
    // workspace 全体の解決結果から、製品のビルドで Cargo が報告したものだけを選ぶ。
    for package in &metadata.packages {
        if !built.remove(&package.id) {
            continue;
        }
        let name = &package.name;
        let version = package.version.to_string();
        if !output.is_empty() {
            output.extend_from_slice(b"\n\n");
        }
        if package.source.is_none()
            && name.as_str() == "moq-video"
            && package.manifest_path == metadata.workspace_root.join("vendor/moq-video/Cargo.toml")
            && package.license.as_deref() == Some("MIT OR Apache-2.0")
        {
            writeln!(output, "===== {name} {version} (MIT) =====")?;
            write!(
                output,
                "https://crates.io/crates/{name}/{version} (modified by Project_Iota: Windows hardware encoder selection)"
            )?;
            append_files(&mut output, package)?;
            continue;
        }
        let source = package.source.as_ref().filter(|s| s.is_crates_io());
        let license = package.license.as_deref().filter(|s| !s.trim().is_empty());
        let (Some(source), Some(license)) = (source, license) else {
            return Err(format!("{name} {version} の配布元とライセンスを確認してください").into());
        };
        let checksum = packages
            .iter()
            .find(|p| {
                p.get("name").and_then(toml::Value::as_str) == Some(name.as_str())
                    && p.get("version").and_then(toml::Value::as_str) == Some(&version)
                    && p.get("source").and_then(toml::Value::as_str) == Some(&source.repr)
            })
            .and_then(|p| p.get("checksum")?.as_str())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| format!("Cargo.lock で {name} {version} の SHA-256 を確認できません"))?;
        writeln!(output, "===== {name} {version} ({license}) =====")?;
        write!(output, "https://crates.io/crates/{name}/{version}")?;
        if license.contains("MPL-2.0") {
            write!(
                output,
                "\nUnmodified source code (MPL-2.0): https://crates.io/api/v1/crates/{name}/{version}/download\nSHA-256: {checksum}"
            )?;
        }
        append_files(&mut output, package)?;
    }
    if !built.is_empty() || output.is_empty() {
        return Err(format!("ビルド結果と依存一覧を照合できません: {built:?}").into());
    }
    output.push(b'\n');
    Ok(output)
}

fn append_files(output: &mut Vec<u8>, package: &Package) -> Result<()> {
    let dir = package
        .manifest_path
        .parent()
        .ok_or("依存元のディレクトリが不明です")?;
    let mut files = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    files.sort_by_key(|f| f.file_name());
    let mut has_license = false;
    for file in files {
        let name = file
            .file_name()
            .into_string()
            .map_err(|_| "表示ファイル名を読み取れません")?;
        let lower = name.to_ascii_lowercase();
        if lower == "licenses" && file.file_type()?.is_dir() {
            let mut texts = fs::read_dir(file.path())?.collect::<std::io::Result<Vec<_>>>()?;
            texts.sort_by_key(|f| f.file_name());
            for text in texts {
                if text.file_type()?.is_file()
                    && text.path().extension().is_some_and(|e| e == "txt")
                {
                    write!(
                        output,
                        "\n\n--- {name}/{} ---\n",
                        text.file_name().to_string_lossy()
                    )?;
                    output.extend_from_slice(&read_nonempty(&text.path())?);
                    has_license = true;
                }
            }
            continue;
        }
        let license = lower.starts_with("license")
            || lower.starts_with("licence")
            || lower.starts_with("copying");
        if license || lower.starts_with("notice") || lower.starts_with("copyright") {
            write!(output, "\n\n--- {name} ---\n")?;
            output.extend_from_slice(&read_nonempty(&file.path())?);
            has_license |= license;
        }
    }
    if !has_license {
        // ワークスペースのルートだけにライセンスを置く配布元。確認した版に限定する。
        let version = package.version.to_string();
        let text = match (
            package.name.as_str(),
            version.as_str(),
            package.license.as_deref(),
            package.repository.as_deref(),
        ) {
            ("hang", "0.22.7", ..)
            | ("kio", "0.7.4", ..)
            | ("kio-macros", "0.7.0", ..)
            | ("kixel-net", "0.1.2", ..)
            | ("moq-json" | "moq-net", "0.22.6", ..)
            | ("moq-msf", "0.22.2", ..)
            | ("moq-mux", "0.22.11", ..)
                if package.license.as_deref() == Some("MIT OR Apache-2.0")
                    && package.repository.as_deref() == Some("https://github.com/moq-dev/moq") =>
            {
                include_str!("../../vendor/moq-video/LICENSE-MIT")
            }
            (
                "ebml-iterable-specification" | "ebml-iterable-specification-derive",
                "0.4.0",
                Some("MIT"),
                Some("https://github.com/austinleroy/ebml-iterable"),
            ) => include_str!("../../vendor/licenses/ebml-iterable-MIT.txt"),
            _ => return Err(format!("ライセンス本文がありません: {dir}").into()),
        };
        write!(output, "\n\n--- LICENSE-MIT ---\n{text}")?;
    }
    Ok(())
}
