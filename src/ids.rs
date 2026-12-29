//! 外部の要求 ID と形式の世代は起動をまたいで再利用しない。
use crate::{Code, Error, Result};
use serde::Serializer;
use std::sync::LazyLock;

static INSTANCE: LazyLock<String> = LazyLock::new(|| {
    let guid = windows_core::GUID::new().expect("process instance UUID");
    format!("{:032x}", guid.to_u128())
});
pub fn instance() -> &'static str {
    &INSTANCE
}
pub fn request(n: u64) -> String {
    format!("{}-r{n}", instance())
}
pub fn generation(n: u64) -> String {
    format!("{}-g{n}", instance())
}
pub fn serialize<S: Serializer>(n: &u64, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&request(*n))
}
pub fn serialize_generation<S: Serializer>(n: &u64, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&generation(*n))
}
fn parse(key: &str, kind: &str) -> Option<u64> {
    let suffix = key.strip_prefix(instance())?.strip_prefix(kind)?;
    let n = suffix.parse::<u64>().ok()?;
    (n != 0 && n.to_string() == suffix).then_some(n)
}
// 起動 ID はプロセス内で不変。入力スレッドへ渡す前に照合する。
pub fn check_instance(expected: Option<&str>) -> Result<()> {
    match expected {
        None => Ok(()),
        Some("") => Err(
            Error::new(Code::InvalidArgument, "instance_id に空文字は使えません")
                .at("/instance_id"),
        ),
        Some(id) if id == instance() => Ok(()),
        Some(_) => Err(Error::new(
            Code::InstanceMismatch,
            "指定された起動 ID と一致しないため、要求を受け付けませんでした",
        )
        .at("/instance_id")),
    }
}
pub fn request_number(key: &str, expected: Option<&str>) -> Result<u64> {
    if key.is_empty() {
        return Err(
            Error::new(Code::InvalidArgument, "request_id に空文字は使えません").at("/request_id"),
        );
    }
    check_instance(expected)?;
    parse(key, "-r").ok_or_else(|| {
        Error::new(
            Code::RequestNotFound,
            "現在の起動で受け付けた非同期要求の request_id を指定してください",
        )
    })
}
pub fn generation_number(key: &str) -> Result<u64> {
    if key.is_empty() {
        return Err(
            Error::new(Code::InvalidArgument, "generation に空文字は使えません").at("/generation"),
        );
    }
    parse(key, "-g").ok_or_else(|| {
        Error::new(
            Code::FormatChanged,
            "指定された接続世代が無効です。形式を再取得し、返された generation をそのまま指定してください",
        )
    })
}
