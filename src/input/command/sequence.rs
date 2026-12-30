//! 操作列を機器に依存しない検査と入力スレッドでの一括受付に分ける。
use super::{Command, Protocol, Row, Time, Timing, invalid};
use crate::{Error, Result, error::object, operations::no_null_default};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

impl Timing {
    fn times(&self, start: i64, index: usize) -> Result<(i64, Option<i64>)> {
        let add = |base: i64, delta, field| {
            base.checked_add(delta).ok_or_else(|| {
                invalid("予定時刻が 64 ビット符号付き整数の上限を超えています")
                    .at(format!("/commands/{index}/{field}"))
            })
        };
        let time = match self.at_us {
            Some(t) => t,
            None => add(start, self.offset_us.unwrap_or(0), "offset_us")?,
        };
        let release = self
            .hold_us
            .map(|us| add(time, us, "hold_us"))
            .transpose()?;
        Ok((time, release))
    }
}
// 操作記録で省略と明示した既定値を区別するため、展開前は Option のまま保持する。
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Sequence")]
pub struct Request {
    /// status の instance_id と一致する起動でのみ実行する。省略時は照合しない。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="String",length(min=1),transform=no_null_default)]
    instance_id: Option<String>,
    /// 操作列の開始予定時刻（サーバー時計、マイクロ秒）。省略時は相対時刻指定なら受付時刻、絶対時刻指定なら最小の at_us を使う。絶対時刻指定で明示する場合は最小の at_us 以前に限る。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Time",transform=no_null_default)]
    start_us: Option<i64>,
    /// 操作命令の配列。全行で at_us を指定するか、全行で省略する。同時刻は配列順に実行する。各行は patch か replace のどちらか一方だけを指定する。
    #[schemars(length(min = 1))]
    commands: Vec<Row>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    capture_offsets_us: Option<Vec<i64>>,
}
pub(in crate::input) struct Plan {
    pub start: i64,
    pub actions: Vec<(i64, Command)>,
}
impl Request {
    pub fn offsets(&self) -> &[i64] {
        self.capture_offsets_us.as_deref().unwrap_or_default()
    }
    pub fn parse(value: &Value, allow_captures: bool, max: usize) -> Result<Self> {
        let fields = object(value, "")?;
        if !allow_captures && fields.contains_key("capture_offsets_us") {
            return Err(
                invalid("capture_offsets_us は MCP の act_and_observe 専用です")
                    .at("/capture_offsets_us"),
            );
        }
        let commands = value["commands"]
            .as_array()
            .ok_or_else(|| invalid("commands は配列で指定してください").at("/commands"))?;
        // 1 行は最低でも 1 命令。hold_us を含めた展開後の総数は prepare で検査する。
        if commands.len() > max {
            return Err(Error::new(
                crate::Code::CommandLimitExceeded,
                format!(
                    "操作列は {} 行あります。上限は {max} 行です",
                    commands.len()
                ),
            )
            .at("/commands"));
        }
        for (i, row) in commands.iter().enumerate() {
            let map = object(row, format_args!("/commands/{i}"))?;
            for key in ["patch", "replace"] {
                if let Some(part) = map.get(key) {
                    let inner = object(part, format_args!("/commands/{i}/{key}"))?;
                    if inner.get("dpad").is_some_and(|v| !v.is_string()) {
                        return Err(invalid("dpad は文字列で指定してください")
                            .at(format!("/commands/{i}/{key}/dpad")));
                    }
                }
            }
        }
        crate::error::decode(value)
    }
    pub(in crate::input) fn prepare(self, max: usize) -> Result<Prepared> {
        let count = self.commands.len()
            + self
                .commands
                .iter()
                .filter(|c| c.timing().hold_us.is_some())
                .count();
        if count == 0 {
            return Err(invalid("命令を 1 件以上指定してください").at("/commands"));
        }
        if self.start_us.is_some_and(|t| t < 0) {
            return Err(invalid("start_us は 0 以上で指定してください").at("/start_us"));
        }
        let absolute = self.commands[0].timing().at_us.is_some();
        let mut earliest = i64::MAX;
        let mut end = 0;
        // 受付基準の列だけは 0 を仮の起点とし、入力スレッドで加算を再検査する。
        for (index, cmd) in self.commands.iter().enumerate() {
            let t = cmd.timing();
            if t.at_us.is_some() != absolute {
                return Err(invalid("at_us は全行に指定するか全行で省略してください")
                    .at(format!("/commands/{index}/at_us")));
            }
            if let Some(at) = t.at_us {
                if t.offset_us.is_some() {
                    return Err(invalid("at_us と offset_us は併用できません")
                        .at(format!("/commands/{index}/offset_us")));
                }
                if at < 0 {
                    return Err(invalid("at_us は 0 以上で指定してください")
                        .at(format!("/commands/{index}/at_us")));
                }
            }
            cmd.check(index)?;
            let (time, release) = t.times(self.start_us.unwrap_or(0), index)?;
            earliest = earliest.min(time);
            end = end.max(release.unwrap_or(time));
        }
        let start = self.start_us.or(absolute.then_some(earliest));
        if self.start_us.is_some_and(|t| t > earliest) {
            return Err(
                invalid("start_us は最も早い at_us 以前の時刻を指定してください").at("/start_us"),
            );
        }
        let duration = end - start.unwrap_or(0);
        let mut prev = -1;
        for (i, us) in self.offsets().iter().copied().enumerate() {
            if us <= prev || us >= duration {
                return Err(invalid(
                    "capture_offsets_us は 0 以上で操作終了予定より前の、重複のない昇順で指定してください",
                ).at(format!("/capture_offsets_us/{i}")));
            }
            prev = us;
        }
        // 無効な hold_us を解除命令に数えて上限超過と誤報しない。
        if count > max {
            return Err(Error::new(
                crate::Code::CommandLimitExceeded,
                format!("展開後の命令数は {count} 件です。上限は {max} 件です"),
            )
            .at("/commands"));
        }
        crate::ids::check_instance(self.instance_id.as_deref())?;
        Ok(Prepared {
            start,
            request: self,
            count,
        })
    }
}

pub(in crate::input) struct Prepared {
    start: Option<i64>,
    request: Request,
    count: usize,
}

impl Prepared {
    pub(in crate::input) fn request(&self) -> &Request {
        &self.request
    }

    pub(in crate::input) fn plan(
        self,
        accepted: i64,
        protocol: Protocol,
        free: usize,
    ) -> Result<Plan> {
        let Self {
            request,
            count,
            start,
        } = self;
        let start = start.unwrap_or(accepted);
        if count > free {
            return Err(Error::new(
                crate::Code::QueueFull,
                format!("展開後の命令数は {count} 件ですが、予約枠の空きは {free} 件です"),
            )
            .at("/commands"));
        }
        let mut actions = Vec::with_capacity(count);
        for (index, cmd) in request.commands.into_iter().enumerate() {
            let changes = cmd.changes();
            changes.check_device(protocol, index)?;
            let (time, release) = cmd.timing().times(start, index)?;
            let reset = release.map(|r| (r, changes.release()));
            actions.push((time, cmd.into()));
            if let Some(reset) = reset {
                actions.push(reset)
            }
        }
        Ok(Plan { start, actions })
    }
}
