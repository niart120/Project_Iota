//! 1 行の操作と、予約キューに入れる基本命令。時刻の確定は sequence で行う。
mod sequence;
pub(super) use sequence::Prepared;
pub use sequence::Request;

use super::{device::Protocol, invalid};
use crate::operations::no_null_default;
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::collections::BTreeSet;

// 数値は Switch のハット値と一致。3DS ではビット列に変換する。
#[derive(Serialize, Deserialize, Clone, Copy, Default, schemars::JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[schemars(inline)]
pub(super) enum Dpad {
    Up,
    UpRight,
    Right,
    DownRight,
    Down,
    DownLeft,
    Left,
    UpLeft,
    #[default]
    Center,
}
#[derive(Default, Clone, Serialize, schemars::JsonSchema)]
// 状態は同じ機器の replace にそのまま渡せる。補足情報は InputStatus に置く。
#[schemars(deny_unknown_fields)]
pub(crate) struct State {
    #[schemars(with = "BTreeSet<Button>")]
    /// 現在押下中のボタン名一覧。
    pub(super) buttons: BTreeSet<String>,
    /// 現在の方向キー状態。
    pub(super) dpad: Dpad,
    #[schemars(with = "[Axis;2]")]
    /// 左スティック座標 [x, y]。各軸 -100～100 で、右と下が正、[0, 0] が中心。
    pub(super) left: [i8; 2],
    #[schemars(with = "[Axis;2]")]
    /// 右スティック座標 [x, y]。各軸 -100～100 で、右と下が正、[0, 0] が中心。
    pub(super) right: [i8; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Touch")]
    /// タッチ座標 [x, y]。下画面左上を原点とし X は 0～319、Y は 0～239。[] は非接触。タッチ対応機器のみ出力。
    pub(super) touch: Option<Vec<u16>>,
}
impl State {
    pub(super) fn neutral(protocol: Protocol) -> Self {
        Self {
            touch: protocol.touch().then(Vec::new),
            ..Self::default()
        }
    }
    fn reset(&mut self) {
        self.buttons.clear();
        self.left = [0, 0];
        self.right = [0, 0];
        self.dpad = Dpad::Center;
        if let Some(touch) = &mut self.touch {
            touch.clear();
        }
    }
}

#[derive(JsonSchema)]
#[schemars(inline)]
#[allow(dead_code)]
struct Axis(#[schemars(range(min=-100,max=100))] i8);
#[derive(JsonSchema)]
#[schemars(inline)]
#[allow(dead_code)]
pub(crate) struct Time(#[schemars(range(min=0,max=i64::MAX))] i64);
#[derive(JsonSchema)]
#[schemars(extend("enum" = Protocol::Mock.capabilities().buttons))]
#[allow(dead_code)]
struct Button(String);
#[derive(JsonSchema)]
#[schemars(untagged)]
#[schemars(inline)]
#[allow(dead_code)]
enum Touch {
    Release(#[schemars(length(max = 0))] Vec<u16>),
    #[schemars(extend("items"={"type":"integer"}))]
    Point(
        #[schemars(range(max = 319))] u16,
        #[schemars(range(max = 239))] u16,
    ),
}

#[derive(Deserialize, Serialize, Clone, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Full {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="BTreeSet<Button>",transform=no_null_default)]
    /// 押下状態にするボタン名の配列。省略時は全ボタン解除。
    buttons: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Dpad",transform=no_null_default)]
    /// 方向キーの状態。省略時は CENTER。
    dpad: Option<Dpad>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="[Axis;2]",transform=no_null_default)]
    /// 左スティック座標 [x, y]。各軸 -100～100 で、右と下が正。省略時は [0, 0]。
    left: Option<[i8; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="[Axis;2]",transform=no_null_default)]
    /// 右スティック座標 [x, y]。各軸 -100～100 で、右と下が正。省略時は [0, 0]。
    right: Option<[i8; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Touch",transform=no_null_default)]
    /// タッチ座標 [x, y]。下画面左上を原点とし X は 0～319、Y は 0～239。[] で離す。省略時は非接触。
    touch: Option<Vec<u16>>,
}
#[derive(Deserialize, Serialize, Clone, JsonSchema)]
#[serde(deny_unknown_fields)]
// 通常のプロパティから生成クライアントの型を作り、変更対象の存在だけを追加で制約する。
#[schemars(extend("allOf"=[{"anyOf":[
    {"required":["press"],"properties":{"press":{"minItems":1}}},
    {"required":["release"],"properties":{"release":{"minItems":1}}},
    {"required":["dpad"]},{"required":["left"]},{"required":["right"]},{"required":["touch"]}
]}]))]
struct Patch {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="BTreeSet<Button>",transform=no_null_default)]
    /// 新たに押すボタン名の配列。
    press: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="BTreeSet<Button>",transform=no_null_default)]
    /// 離すボタン名の配列。同じ行の press と重複不可。
    release: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Dpad",transform=no_null_default)]
    /// 変更する方向キーの状態。
    dpad: Option<Dpad>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="[Axis;2]",transform=no_null_default)]
    /// 変更する左スティック座標 [x, y]。各軸 -100～100 で、右と下が正、[0, 0] が中心。
    left: Option<[i8; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="[Axis;2]",transform=no_null_default)]
    /// 変更する右スティック座標 [x, y]。各軸 -100～100 で、右と下が正、[0, 0] が中心。
    right: Option<[i8; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Touch",transform=no_null_default)]
    /// 変更するタッチ座標 [x, y]。下画面左上を原点とし X は 0～319、Y は 0～239。[] で離す。
    touch: Option<Vec<u16>>,
}
#[derive(Deserialize, Serialize, Clone, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Timing {
    /// 絶対時刻（サーバー時計、マイクロ秒）。使う場合は全行に指定し、offset_us は省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Time",transform=no_null_default)]
    at_us: Option<i64>,
    /// 開始予定時刻からの経過時間（マイクロ秒）。相対時刻指定で省略すると 0。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="Time",transform=no_null_default)]
    offset_us: Option<i64>,
    /// 予定時刻からの保持時間（マイクロ秒）。押下するボタン、中心以外の方向キー・スティック、接触中のタッチ（[0, 0] を含む）をまとめて解除する。解除だけの行には指定できない。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default,with="i64",transform=no_null_default,range(min=1,max=i64::MAX))]
    hold_us: Option<i64>,
}

#[derive(Serialize, Clone, JsonSchema)]
#[schemars(deny_unknown_fields,extend("not"={"required":["at_us","offset_us"]}))]
struct PatchRow {
    #[serde(flatten)]
    timing: Timing,
    /// 指定した要素だけを変更する差分指定。
    patch: Patch,
}
#[derive(Serialize, Clone, JsonSchema)]
#[schemars(deny_unknown_fields,extend("not"={"required":["at_us","offset_us"]}))]
struct ReplaceRow {
    #[serde(flatten)]
    timing: Timing,
    /// 全要素を置き換える指定。省略した要素は中立に戻り、空オブジェクト {} で全解除になる。未実行の予約は残る。
    replace: Full,
}
// untagged の一致失敗がすべて行単位のエラーになるのを避ける。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    at_us: Option<i64>,
    offset_us: Option<i64>,
    hold_us: Option<i64>,
    patch: Option<Patch>,
    replace: Option<Full>,
}
impl TryFrom<Fields> for Row {
    type Error = &'static str;
    fn try_from(fields: Fields) -> std::result::Result<Self, Self::Error> {
        let Fields {
            at_us,
            offset_us,
            hold_us,
            patch,
            replace,
        } = fields;
        let timing = Timing {
            at_us,
            offset_us,
            hold_us,
        };
        match (patch, replace) {
            (Some(patch), None) => Ok(Self::Patch(PatchRow { timing, patch })),
            (None, Some(replace)) => Ok(Self::Replace(ReplaceRow { timing, replace })),
            _ => Err("patch または replace のどちらか 1 つを指定してください"),
        }
    }
}
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged, try_from = "Fields")]
#[schemars(!try_from)]
enum Row {
    Patch(PatchRow),
    Replace(ReplaceRow),
}
impl Row {
    fn timing(&self) -> &Timing {
        match self {
            Self::Patch(row) => &row.timing,
            Self::Replace(row) => &row.timing,
        }
    }

    fn check(&self, index: usize) -> Result<()> {
        let t = self.timing();
        if t.offset_us.is_some_and(|n| n < 0) {
            return Err(invalid("offset_us は 0 以上で指定してください")
                .at(format!("/commands/{index}/offset_us")));
        }
        if t.hold_us.is_some_and(|n| n <= 0) {
            return Err(invalid("hold_us は 1 以上で指定してください")
                .at(format!("/commands/{index}/hold_us")));
        }
        let changes = self.changes();
        if matches!(self, Self::Patch(_)) && changes.is_empty() {
            return Err(invalid("変更する入力がありません").at(format!("/commands/{index}/patch")));
        }
        changes.validate(index)?;
        if t.hold_us.is_some() && !changes.active() {
            return Err(
                invalid("保持する入力がありません").at(format!("/commands/{index}/hold_us"))
            );
        }
        Ok(())
    }
    fn changes(&self) -> Changes<'_> {
        match self {
            Self::Patch(PatchRow { patch: p, .. }) => Changes {
                key: "patch",
                press_key: "press",
                press: p.press.as_deref().unwrap_or_default(),
                release: p.release.as_deref().unwrap_or_default(),
                dpad: p.dpad,
                left: p.left,
                right: p.right,
                touch: p.touch.as_deref(),
            },
            Self::Replace(ReplaceRow { replace: p, .. }) => Changes {
                key: "replace",
                press_key: "buttons",
                press: p.buttons.as_deref().unwrap_or_default(),
                release: &[],
                dpad: p.dpad,
                left: p.left,
                right: p.right,
                touch: p.touch.as_deref(),
            },
        }
    }
}

// 検査用の借用。ボタン名や座標を複製せず、元の指定位置をエラーに残す。
struct Changes<'a> {
    key: &'static str,
    press_key: &'static str,
    press: &'a [String],
    release: &'a [String],
    dpad: Option<Dpad>,
    left: Option<[i8; 2]>,
    right: Option<[i8; 2]>,
    touch: Option<&'a [u16]>,
}

impl Changes<'_> {
    fn is_empty(&self) -> bool {
        self.press.is_empty()
            && self.release.is_empty()
            && self.dpad.is_none()
            && self.left.is_none()
            && self.right.is_none()
            && self.touch.is_none()
    }

    fn validate(&self, index: usize) -> Result<()> {
        let mut seen = BTreeSet::new();
        for (key, values) in [(self.press_key, self.press), ("release", self.release)] {
            for (j, name) in values.iter().enumerate() {
                if !seen.insert(name) {
                    return Err(invalid("同じボタンが重複して指定されています")
                        .at(format!("/commands/{index}/{}/{key}/{j}", self.key)));
                }
            }
        }
        for (name, stick) in [("left", self.left), ("right", self.right)] {
            if let Some(stick) = stick
                && let Some(axis) = stick.iter().position(|n| !(-100..=100).contains(n))
            {
                return Err(
                    invalid("スティックの各軸は -100～100 の範囲で指定してください")
                        .at(format!("/commands/{index}/{}/{name}/{axis}", self.key)),
                );
            }
        }
        if let Some(touch) = self.touch {
            match touch {
                [] => {}
                [x, y] => {
                    if *x >= 320 {
                        return Err(invalid("タッチの x 座標は 0～319 の範囲で指定してください")
                            .at(format!("/commands/{index}/{}/touch/0", self.key)));
                    }
                    if *y >= 240 {
                        return Err(invalid("タッチの y 座標は 0～239 の範囲で指定してください")
                            .at(format!("/commands/{index}/{}/touch/1", self.key)));
                    }
                }
                _ => {
                    return Err(invalid(
                        "touch は座標 [x, y] または解除用の [] で指定してください",
                    )
                    .at(format!("/commands/{index}/{}/touch", self.key)));
                }
            }
        }
        self.check_buttons(index, super::device::known_button, |name| {
            Error::new(
                crate::Code::InvalidArgument,
                format!("未知のボタン名です: {name}"),
            )
        })
    }

    fn check_buttons(
        &self,
        index: usize,
        supports: impl Fn(&str) -> bool,
        error: impl Fn(&str) -> Error,
    ) -> Result<()> {
        for (key, values) in [(self.press_key, self.press), ("release", self.release)] {
            for (j, name) in values.iter().enumerate() {
                if !supports(name) {
                    return Err(error(name).at(format!("/commands/{index}/{}/{key}/{j}", self.key)));
                }
            }
        }
        Ok(())
    }

    fn check_device(&self, protocol: Protocol, index: usize) -> Result<()> {
        if protocol != Protocol::Mock {
            self.check_buttons(
                index,
                |name| protocol.supports(name),
                |name| {
                    Error::new(
                        crate::Code::UnsupportedInput,
                        format!("接続機器がボタン {name} に対応していません"),
                    )
                },
            )?;
        }
        if self.touch.is_some() && !protocol.touch() {
            return Err(Error::new(
                crate::Code::UnsupportedInput,
                "タッチは 3DS と mock でのみ使用できます",
            )
            .at(format!("/commands/{index}/{}/touch", self.key)));
        }
        Ok(())
    }

    fn active(&self) -> bool {
        !self.press.is_empty()
            || !matches!(self.dpad, None | Some(Dpad::Center))
            || self.left.unwrap_or_default() != [0, 0]
            || self.right.unwrap_or_default() != [0, 0]
            || self.touch.is_some_and(|t| !t.is_empty())
    }
    fn release(&self) -> Command {
        Command {
            replace: false,
            patch: Patch {
                press: None,
                release: Some(self.press.to_vec()),
                dpad: self
                    .dpad
                    .filter(|x| !matches!(x, Dpad::Center))
                    .map(|_| Dpad::Center),
                left: self.left.filter(|x| *x != [0, 0]).map(|_| [0, 0]),
                right: self.right.filter(|x| *x != [0, 0]).map(|_| [0, 0]),
                touch: self.touch.filter(|x| !x.is_empty()).map(|_| vec![]),
            },
        }
    }
}

pub(super) struct Command {
    replace: bool,
    patch: Patch,
}
impl From<Row> for Command {
    fn from(row: Row) -> Self {
        match row {
            Row::Patch(p) => Self {
                replace: false,
                patch: p.patch,
            },
            Row::Replace(r) => {
                let Full {
                    buttons,
                    dpad,
                    left,
                    right,
                    touch,
                } = r.replace;
                Self {
                    replace: true,
                    patch: Patch {
                        press: buttons,
                        release: None,
                        dpad,
                        left,
                        right,
                        touch,
                    },
                }
            }
        }
    }
}
impl Command {
    pub fn apply(self, state: &mut State) {
        if self.replace {
            state.reset()
        }
        let p = self.patch;
        for name in p.release.into_iter().flatten() {
            state.buttons.remove(&name);
        }
        state.buttons.extend(p.press.into_iter().flatten());
        if let Some(d) = p.dpad {
            state.dpad = d;
        }
        if let Some(x) = p.left {
            state.left = x
        }
        if let Some(x) = p.right {
            state.right = x
        }
        if p.touch.is_some() {
            state.touch = p.touch
        }
    }
}
