use super::{
    Result, Sample, Trial,
    stream::{NAMES, Window},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::Path,
};

#[derive(serde::Serialize)]
struct Distribution {
    n: usize,
    early: usize,
    median: i64,
    p95: i64,
    p99: i64,
    p999: i64,
    max: i64,
}

// 順位は n × p の切り上げ。偶数件の中央値も補間しない。
fn distribution(mut samples: Vec<i64>) -> Option<Distribution> {
    samples.sort_unstable();
    let max = *samples.last()?;
    let n = samples.len();
    let rank = |per_mille: usize| samples[(n * per_mille).div_ceil(1_000) - 1];
    Some(Distribution {
        n,
        early: samples.partition_point(|v| *v < 0),
        median: rank(500),
        p95: rank(950),
        p99: rank(990),
        p999: rank(999),
        max,
    })
}

impl Distribution {
    fn exceeds_input(&self) -> bool {
        self.median > 2_000 || self.p95 > 5_000 || self.p99 > 10_000
    }

    fn exceeds_media(&self) -> bool {
        self.median > 10_000 || self.p95 > 20_000
    }
}

struct ControlStats {
    reserved: Option<Distribution>,
    immediate: Option<Distribution>,
    mcp: Option<Distribution>,
    raw: Option<Distribution>,
    png: Option<Distribution>,
}

impl ControlStats {
    fn from_rows(rows: &[Sample]) -> Self {
        let metric = |value: fn(&Sample) -> i64| distribution(rows.iter().map(value).collect());
        Self {
            reserved: distribution(rows.iter().flat_map(|r| r.delays).collect()),
            immediate: metric(|r| r.immediate_us),
            mcp: metric(|r| r.observe_us),
            raw: metric(|r| r.raw.response_us),
            png: metric(|r| r.png.response_us),
        }
    }

    fn review(&self, period: &str, review: &mut BTreeSet<String>) {
        let input = Distribution::exceeds_input as fn(&Distribution) -> bool;
        let media = Distribution::exceeds_media as fn(&Distribution) -> bool;
        for (name, stats, exceeds) in [
            ("予約入力", &self.reserved, input),
            ("即時入力", &self.immediate, input),
            ("MCP PNG", &self.mcp, media),
            ("HTTP RAW", &self.raw, media),
            ("HTTP PNG", &self.png, media),
        ] {
            if stats.as_ref().is_some_and(exceeds) {
                review.insert(format!("{name}: {period}で遅延超過"));
            }
        }
    }
}

#[derive(Default)]
struct Stream {
    windows: u32,
    elapsed_us: i64,
    n: usize,
    missed: u64,
    max_gap_us: i64,
}

#[derive(Default)]
pub struct Records {
    regression: bool,
    streams: BTreeMap<&'static str, Stream>,
    review: BTreeSet<String>,
}

impl Records {
    pub fn new(regression: bool) -> Self {
        Self {
            regression,
            ..Self::default()
        }
    }
    pub fn record(&mut self, dir: &Path, progress: &mut File, row: Window) -> Result<()> {
        let name = row.name;
        let total = self.streams.entry(name).or_default();
        let hz = if name.starts_with("video") {
            60.0
        } else {
            100.0
        };
        let expected = (row.elapsed_us - total.elapsed_us) as f64 * hz / 1e6;
        let n = row.samples.len();
        let bytes: Vec<_> = row.samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        File::options()
            .create(true)
            .append(true)
            .open(dir.join(format!("{name}.i64")))?
            .write_all(&bytes)?;
        let latency = distribution(row.samples).ok_or("空の区間です")?;
        let covered = (0..1_000_000).contains(&(row.elapsed_us - i64::from(row.end_s) * 1_000_000))
            && expected > 0.0
            && (n as f64 + row.missed as f64 - expected).abs() <= (expected * 0.01).max(3.0);
        let record = json!({
            "name":name, "end_s":row.end_s, "elapsed_us":row.elapsed_us, "covered":covered,
            "first_seq":row.first, "last_seq":row.last, "missed":row.missed,
            "max_gap_us":row.max_gap_us, "latency_us":latency
        });
        writeln!(progress, "{record}")?;
        println!("{record}");
        total.windows += 1;
        total.elapsed_us = row.elapsed_us;
        total.n += n;
        total.missed += row.missed;
        total.max_gap_us = total.max_gap_us.max(row.max_gap_us);
        if row.missed > 0 {
            self.review.insert(format!("{name}: 連番欠落"));
        }
        if row.max_gap_us > 1_000_000 {
            self.review.insert(format!("{name}: 受信間隔が1秒超"));
        }
        if self.regression && latency.exceeds_media() {
            self.review
                .insert(format!("{name}: {}秒までの区間で遅延超過", row.end_s));
        }
        if !covered {
            return Err(format!(
                "{name}: {}秒までの区間の長さまたは連番の進みが不正です",
                row.end_s
            )
            .into());
        }
        Ok(())
    }
}

impl Trial<'_> {
    pub fn summarize(&mut self) -> Result<Value> {
        let mut missing = Vec::new();
        let mut failed = Vec::new();
        let review = &mut self.records.review;
        let mut streams = BTreeMap::new();
        let seconds = i64::from(self.seconds) * 1_000_000;
        let elapsed = self.run["end_us"]
            .as_i64()
            .zip(self.run["start_us"].as_i64())
            .map(|(end, start)| end - start);
        if let Some(error) = self.run["error"].as_str() {
            missing.push(error.to_owned());
        }
        if elapsed.is_none_or(|t| t < seconds) || self.inputs.len() != self.seconds as usize {
            missing.push("計測期間または予約・観測数の不足".into());
        }
        for name in NAMES {
            let Some(total) = self.records.streams.get(name) else {
                missing.push(format!("{name}: 区間記録なし"));
                continue;
            };
            if total.windows != self.seconds.div_ceil(60)
                || total.elapsed_us < seconds
                || elapsed.is_some_and(|t| t < total.elapsed_us)
            {
                missing.push(format!("{name}: 計測期間の不足または不一致"));
            }
            let file = File::open(self.dir.join(format!("{name}.i64")))?;
            if file.metadata()?.len() != total.n as u64 * 8 {
                return Err(format!("{name}: 生標本の長さが不正です").into());
            }
            let mut reader = BufReader::new(file);
            let mut samples = Vec::with_capacity(total.n);
            for _ in 0..total.n {
                let mut b = [0; 8];
                reader.read_exact(&mut b)?;
                samples.push(i64::from_le_bytes(b));
            }
            let stats = distribution(samples).ok_or("配信標本がありません")?;
            if self.records.regression && stats.exceeds_media() {
                review.insert(format!("{name}: 全期間で遅延超過"));
            }
            streams.insert(
                name,
                json!({"latency_us":stats,"windows":total.windows,
                "missed":total.missed,"max_gap_us":total.max_gap_us}),
            );
        }
        let stats = ControlStats::from_rows(&self.inputs);
        if stats.reserved.as_ref().is_some_and(|d| d.early > 0) {
            failed.push("早期送信");
        }
        if self.records.regression {
            stats.review("全期間", review);
            for (i, rows) in self.inputs.chunks(60).enumerate() {
                ControlStats::from_rows(rows).review(&format!("{}秒からの区間", i * 60), review);
            }
        }
        if self
            .inputs
            .iter()
            .any(|r| r.usage.rss.max(r.usage.private_bytes) > 1_000_000_000)
        {
            review.insert("メモリ使用量が1 GB超".into());
        }
        let cpu_cores = self.inputs.last().and_then(|r| {
            let base = &self.run["baseline"];
            let dt = r.usage.at_us - base["at_us"].as_i64()?;
            if dt <= 0 {
                return None;
            }
            let cpu = r.usage.cpu_us.checked_sub(base["cpu_us"].as_u64()?)?;
            Some(cpu as f64 / dt as f64)
        });
        if self.run["completed"] == true {
            let suffix = format!("-{}", self.run["pid"]);
            if !fs::read_dir(self.dir.join("logs")).is_ok_and(|mut logs| {
                logs.any(|e| {
                    e.is_ok_and(|f| {
                        f.file_name().to_string_lossy().ends_with(&suffix)
                            && f.path().join(".finished").is_file()
                    })
                })
            }) {
                missing.push("終了印なし".into());
            }
            let stderr = fs::read_to_string(self.dir.join("stderr.txt"))?;
            if self.run["recording_errors"] != json!({})
                || stderr.lines().any(|line| {
                    [
                        "[error]",
                        "cleanup:",
                        "diagnostics:",
                        "access:",
                        "events:",
                        "images:",
                    ]
                    .iter()
                    .any(|p| line.starts_with(p))
                })
            {
                failed.push("記録障害またはサーバーエラー");
            }
        }
        let verdict = if !missing.is_empty() {
            "incomplete"
        } else if !failed.is_empty() {
            "failed"
        } else if !review.is_empty() {
            "review_required"
        } else {
            "passed"
        };
        let metric =
            |value: fn(&Sample) -> i64| distribution(self.inputs.iter().map(value).collect());
        Ok(json!({
            "verdict":verdict,"missing":missing,"failed":failed,"review":review,
            "elapsed_us":elapsed,"streams":streams,"input_us":stats.reserved,"observations":self.inputs.len(),
            "min_margin_us":self.inputs.iter().map(|r|r.margin_us).min(),
            "observe_us":stats.mcp,
            "observe_age_us":metric(|r|r.observe_age_us),
            "immediate_us":stats.immediate,
            "raw_us":stats.raw,"raw_age_us":metric(|r|r.raw.age_us),
            "png_us":stats.png,"png_age_us":metric(|r|r.png.age_us),
            "cpu_cores":cpu_cores
        }))
    }
}

#[test]
fn regression_only_gates_latency_review() {
    for enabled in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut records = Records::new(enabled);
        let mut progress = tempfile::tempfile().unwrap();
        records
            .record(
                root.path(),
                &mut progress,
                Window {
                    name: "video",
                    end_s: 1,
                    elapsed_us: 1_000_000,
                    first: 1,
                    last: 60,
                    missed: 1,
                    max_gap_us: 33_333,
                    samples: vec![30_000; 59],
                },
            )
            .unwrap();
        assert!(records.review.iter().any(|msg| msg.contains("連番欠落")));
        assert_eq!(
            records.review.iter().any(|msg| msg.contains("遅延超過")),
            enabled
        );
    }
}

#[test]
fn p999_uses_nearest_rank_without_affecting_verdicts() {
    let short = distribution((1..=999).collect()).unwrap();
    assert_eq!(short.p999, short.max);

    let mut samples = vec![1_000; 998];
    samples.extend([50_000, 30_000]);
    let stats = distribution(samples).unwrap();
    assert_eq!((stats.p99, stats.p999, stats.max), (1_000, 30_000, 50_000));
    assert!(!stats.exceeds_input());
    assert!(!stats.exceeds_media());
}

#[test]
fn latency_review_separates_routes_and_allows_exact_limits() {
    // 100 件の分布で中央値・p95・p99 の境界を独立に確認する。
    let input = |p99| distribution([vec![2_000; 50], vec![5_000; 45], vec![p99; 5]].concat());
    let image =
        |median, p95| distribution([vec![median; 50], vec![p95; 45], vec![50_000; 5]].concat());
    let mut stats = ControlStats {
        reserved: input(10_000),
        immediate: input(10_000),
        mcp: image(10_000, 20_000),
        raw: image(10_000, 20_000),
        png: image(10_000, 20_000),
    };
    let mut review = BTreeSet::new();
    stats.review("全期間", &mut review);
    assert!(review.is_empty());
    stats.immediate = input(10_001);
    stats.raw = image(10_000, 20_001);
    stats.png = image(10_001, 20_000);
    stats.review("全期間", &mut review);
    assert_eq!(review.len(), 3);
    for label in ["即時入力", "HTTP RAW", "HTTP PNG"] {
        assert!(review.iter().any(|r| r.contains(label)));
    }
}
