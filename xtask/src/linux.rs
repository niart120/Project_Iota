//! Linux 配布物。固定リストの通常ファイルだけを新規の検査ディレクトリへ書く。
use crate::{
    Result,
    package::{EXE, FILES},
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::{
    collections::HashSet, fs::File, io, os::unix::fs::PermissionsExt, path::Path, process::Command,
};

pub fn archive(entries: Vec<(&str, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut writer = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for (name, data) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(if name == EXE { 0o755 } else { 0o644 });
        writer.append_data(&mut header, name, data.as_slice())?;
    }
    Ok(writer.into_inner()?.finish()?)
}

pub fn unpack(bytes: &[u8], dir: &Path) -> Result<()> {
    let mut files: HashSet<_> = FILES
        .iter()
        .copied()
        .chain([EXE, "README.md", "third-party/THIRD-PARTY.txt"])
        .collect();
    let mut archive = tar::Archive::new(GzDecoder::new(bytes));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path_bytes();
        let file = files
            .take(std::str::from_utf8(&name)?)
            .ok_or("未知または重複した同梱ファイルです")?;
        if !entry.header().entry_type().is_file()
            || entry.size() == 0
            || entry.header().mode()? != if file == EXE { 0o755 } else { 0o644 }
        {
            return Err(format!("不正な同梱ファイル: {file}").into());
        }
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut out = File::create_new(path)?;
        if io::copy(&mut entry, &mut out)? != entry.size() {
            return Err("同梱ファイルのサイズ不一致".into());
        }
        out.set_permissions(std::fs::Permissions::from_mode(entry.header().mode()?))?;
    }
    // tar の終端以降も gzip の CRC まで読み切る。
    let mut gz = archive.into_inner();
    io::copy(&mut gz, &mut io::sink())?;
    if !files.is_empty() {
        return Err(format!("同梱ファイルの不足: {files:?}").into());
    }
    Ok(())
}

pub fn check_glibc(exe: &Path) -> Result<()> {
    let output = Command::new("readelf")
        .env("LC_ALL", "C")
        .args(["-W", "--version-info"])
        .arg(exe)
        .output()?;
    if !output.status.success() {
        return Err("readelf による glibc の検査に失敗しました".into());
    }
    let version = glibc_version(std::str::from_utf8(&output.stdout)?)?;
    println!("GLIBC {}.{}", version.0, version.1);
    Ok(())
}

fn glibc_version(text: &str) -> Result<(u32, u32)> {
    let mut highest = None;
    for version in text
        .lines()
        .filter_map(|line| line.split_once("Name: GLIBC_").map(|(_, s)| s))
    {
        let mut parts = version
            .split_whitespace()
            .next()
            .ok_or("GLIBC の版が空です")?
            .split('.');
        let v = (
            parts.next().unwrap().parse()?,
            parts.next().ok_or("GLIBC の版が不正です")?.parse()?,
        );
        highest = Some(highest.map_or(v, |old| std::cmp::max(old, v)));
    }
    let v = highest.ok_or("GLIBC の版を確認できません")?;
    if v > (2, 35) {
        return Err(format!("glibc 2.35 を超える要求があります: {}.{}", v.0, v.1).into());
    }
    Ok(v)
}

#[test]
fn glibc_limit_includes_all_requirements() {
    assert_eq!(
        glibc_version("Name: GLIBC_2.35 Flags: none\nName: GLIBC_2.2.5 Flags: none").unwrap(),
        (2, 35)
    );
    assert!(glibc_version("Name: GLIBC_2.36 Flags: none\nName: GLIBC_2.29").is_err());
    assert!(glibc_version("").is_err());
}

#[test]
fn archive_requires_exact_manifest_and_intact_gzip() {
    let entries = || {
        FILES
            .iter()
            .copied()
            .chain([EXE, "README.md", "third-party/THIRD-PARTY.txt"])
            .map(|n| (n, vec![42]))
            .collect::<Vec<_>>()
    };
    let check = |bytes: &[u8]| {
        let root = tempfile::tempdir().unwrap();
        unpack(bytes, root.path())?;
        let mode = root.path().join(EXE).metadata()?.permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        Result::Ok(())
    };
    let mut valid = archive(entries()).unwrap();
    check(&valid).unwrap();
    let last = valid.len() - 8;
    valid[last] ^= 1;
    assert!(check(&valid).is_err());
    let mut invalid = entries();
    invalid.push((EXE, vec![1]));
    assert!(check(&archive(invalid).unwrap()).is_err());
    let mut missing = entries();
    missing.pop();
    assert!(check(&archive(missing).unwrap()).is_err());
}
