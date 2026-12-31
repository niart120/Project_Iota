//! HTTP ルーターと共有型から配布用の OpenAPI を生成する。サーバーの起動や機器への接続は不要。
use crate::{
    Code::{self, *},
    api::{self, wire},
    error, input, media, operations,
};
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use utoipa::{
    Modify, OpenApi,
    openapi::{self, Content, Ref, RefOr, Required, ResponseBuilder},
};

#[derive(OpenApi)]
#[openapi(
    info(title="IOTA HTTP API",version="3.0.0",description=r#"同じ PC 上の IOTA に接続する。認証や事前セッションは不要。最初に `POST /api/v1/status` に `{}` を送り、接続状態と上限を確認する。

**接続と共有範囲**

- `Host` は `127.0.0.1` または `localhost` と待受ポートを使う。`Origin` は省略するか、同じ待受先の HTTP オリジンを使う。CORS で外部サイトには公開しない。
- 全クライアントが機器・押下状態・予約を共有する。通信を切っても受理済みの予約と押下は残る。

**要求と応答**

- POST の本文は `application/json` のオブジェクト（最大 4 MiB）。引数がなくても `{}` を送る。未知の項目、重複キー、明示的な `null` は送らない。
- 整数は小数点・指数・負のゼロ（`-0`）を使わず、0 はそのまま `0` と書く。時刻と時間は符号付き 64 ビットの整数マイクロ秒。JavaScript では安全な整数の範囲に注意する。
- 応答の未知の項目は読み飛ばす。`State` は `replace` に、`InputTarget` は `/input/connect` にそのまま渡せるため、この 2 型には項目を追加しない。
- エラーは `application/problem+json` の `code` で判定する。掲載例にないエラーや入力終了理由もあり得る。実行状況が不明な入力を自動再送しない。"#),
    servers((url="http://127.0.0.1:{port}/api/v1", variables(("port"=(default="10740"))))),
    tags(
        (name="server",description="サーバーの起動状態と単調増加時計"),
        (name="input",description="入力機器の接続と操作列の予約"),
        (name="video",description="映像の取得元、静止画取得と連続配信"),
        (name="audio",description="音声の取得元と PCM 連続配信")
    )
)]
struct Api;

const POST: &[Code] = &[PayloadTooLarge, UnsupportedMediaType];
fn add_defaults(op: &mut openapi::path::Operation, codes: &[Code]) {
    for code in codes {
        op.responses
            .responses
            .entry(code.status().as_str().to_owned())
            .or_insert_with(|| Ref::from_response_name(code.to_string()).into());
    }
}

struct Policy;
impl Modify for Policy {
    fn modify(&self, doc: &mut openapi::OpenApi) {
        for item in doc.paths.paths.values_mut() {
            if let Some(op) = item.post.as_mut() {
                let Some(RefOr::T(body)) = &mut op.request_body else {
                    panic!("POST body missing")
                };
                body.required = Some(Required::True);
                add_defaults(op, POST);
            }
            for op in item.get.iter_mut().chain(item.post.iter_mut()) {
                add_defaults(op, wire::COMMON);
                let responses = &mut op.responses.responses;

                responses.insert(
                    "default".into(),
                    ResponseBuilder::new()
                        .description(
                            "その他のエラー。未知の code でも HTTP ステータスと詳細を保持する。",
                        )
                        .content(
                            "application/problem+json",
                            Content::new(Some(Ref::new(api::schema::<error::Problem>()))),
                        )
                        .build()
                        .into(),
                );
            }
        }
    }
}

// OpenAPI のうち、utoipa のモデルでは表せない部分は書き出し時に合成する。
#[derive(Serialize)]
struct Document {
    #[serde(flatten)]
    api: openapi::OpenApi,
    components: Components,
}
#[derive(Serialize)]
struct Components {
    schemas: BTreeMap<String, Value>,
    responses: BTreeMap<String, openapi::Response>,
    headers: BTreeMap<&'static str, RequiredHeader>,
}
#[derive(Serialize)]
struct RequiredHeader {
    description: &'static str,
    required: bool,
    schema: Ref,
}
// 要求は未知項目を拒否する。応答専用型では項目追加を許し、既存の値の制約を保つ。
fn schemas() -> BTreeMap<String, Value> {
    let mut defs = BTreeMap::new();
    for output in [false, true] {
        let settings = SchemaSettings::draft2020_12();
        let mut settings = if output {
            settings.for_serialize()
        } else {
            settings.for_deserialize()
        };
        settings.definitions_path = "/components/schemas".into();
        let mut g = settings.into_generator();
        if output {
            g.subschema_for::<operations::Clock>();
            g.subschema_for::<operations::Status>();
            g.subschema_for::<operations::Ports>();
            g.subschema_for::<media::Devices>();
            g.subschema_for::<api::InputResponse<input::Receipt>>();
            g.subschema_for::<api::InputResponse<input::Report>>();
            g.subschema_for::<api::InputResponse<input::Cancelled>>();
            g.subschema_for::<error::Problem>();
        } else {
            g.subschema_for::<input::Request>();
            g.subschema_for::<operations::InputOptions>();
            g.subschema_for::<operations::Empty>();
            g.subschema_for::<operations::InputGuard>();
            g.subschema_for::<operations::Connect>();
            g.subschema_for::<operations::VideoConnect>();
            g.subschema_for::<media::VideoModes>();
            g.subschema_for::<operations::Poll>();
            g.subschema_for::<operations::Cancel>();
            g.subschema_for::<api::FrameRequest>();
        }

        for (name, schema) in g.take_definitions(true) {
            // 入出力で同名の型を共有できるのは、制約も一致する場合だけ。
            let entry = defs.entry(name);
            match entry {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(schema);
                }
                std::collections::btree_map::Entry::Occupied(o) => {
                    assert_eq!(o.get(), &schema, "{}", o.key())
                }
            }
        }
    }
    assert!(
        defs.insert(
            wire::BINARY.into(),
            json!({"type":"string","format":"binary"})
        )
        .is_none()
    );
    defs
}

fn document() -> Document {
    let mut api = Api::openapi();
    api.merge(api::specification());
    Policy.modify(&mut api);
    let mut ids = std::collections::BTreeSet::new();
    for (path, item) in &api.paths.paths {
        for op in item.get.iter().chain(item.post.iter()) {
            let id = op.operation_id.as_deref().expect("operationId");
            assert!(!id.is_empty() && ids.insert(id), "operationId: {path}");
            assert!(
                op.summary.as_deref().is_some_and(|s| !s.trim().is_empty()),
                "summary: {path}"
            );
            assert!(
                op.description
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                "description: {path}"
            );
        }
    }
    let generated = api.components.take().unwrap_or_default();
    assert!(
        generated == openapi::Components::default(),
        "unexpected utoipa components"
    );
    let headers = [
        (
            "Width",
            "返却する画像の幅（ピクセル）。",
            format!("{}/properties/width", api::schema::<media::Video>()),
        ),
        (
            "Height",
            "返却する画像の高さ（ピクセル）。",
            format!("{}/properties/height", api::schema::<media::Video>()),
        ),
        (
            "At-Us",
            "画像の取得時刻（サーバー時計、マイクロ秒）。",
            format!("{}/properties/now_us", api::schema::<operations::Clock>()),
        ),
        (
            "Generation",
            "取得元の接続世代。",
            format!("{}/properties/generation", api::schema::<media::Video>()),
        ),
    ]
    .into_iter()
    .map(|(key, description, path)| {
        (
            key,
            RequiredHeader {
                description,
                required: true,
                schema: Ref::new(path),
            },
        )
    })
    .collect();
    let responses = wire::COMMON
        .iter()
        .chain(POST)
        .map(|code| (code.to_string(), wire::problem(std::slice::from_ref(code))))
        .collect();
    Document {
        api,
        components: Components {
            schemas: schemas(),
            responses,
            headers,
        },
    }
}

fn render() -> String {
    let mut text = serde_json::to_string_pretty(&document()).unwrap();
    text.push('\n');
    text
}

const OPENAPI: &str = "docs/openapi.json";

#[test]
fn published_openapi_is_current() {
    assert!(
        std::fs::read_to_string(OPENAPI).unwrap() == render(),
        "docs/openapi.json を更新してください。cargo test --locked export_contract -- --ignored"
    );
}

#[test]
#[ignore = "配布用の OpenAPI を明示的に更新する"]
fn export_contract() {
    std::fs::write(OPENAPI, render()).unwrap();
}
