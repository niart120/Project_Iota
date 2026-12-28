"""Standalone, offline plots for report.py."""

from html import escape


def table(headers, rows):
    def cell(v):
        if isinstance(v, float):
            return f"{v:,.3f}"
        return escape(str(v)) if v is not None else "—"

    return (
        "<div><table><tr>"
        + "".join(f"<th>{escape(k)}</th>" for k in headers)
        + "</tr>"
        + "".join(
            "<tr>" + "".join(f"<td>{cell(v)}</td>" for v in row) + "</tr>"
            for row in rows
        )
        + "</table></div>"
    )


def plot(name, series, threshold=None):
    points = [v for _, values in series for v in values if v is not None]
    if not points:
        return ""
    top = max(*points, threshold or 1) * 1.1

    def y(v):
        return 158 - 142 * v / top

    count = len(series[0][1])
    parts = [
        f'<h3>{escape(name)}</h3><svg viewBox="0 0 930 188"><path d="M90 10V158H900" fill="none" stroke="#bccbd8"/>',
        f'<text x="84" y="18" text-anchor="end">{top:,.2f}</text><text x="84" y="158" text-anchor="end">0</text>',
        '<text x="90" y="180">1 分目</text>',
        f'<text x="900" y="180" text-anchor="end">{count} 分目</text>',
    ]
    if threshold:
        parts.append(
            f'<path d="M90 {y(threshold)}H900" stroke="#c14719" stroke-dasharray="6 4"/>'
        )
    legend = []
    for (label, vals), color in zip(
        series, ["#005db0", "#008468", "#843fc0", "#b35713"], strict=False
    ):
        legend.append(f'<b style="color:{color}">{escape(label)}</b>')
        path = []
        for i, value in enumerate(vals):
            if value is None:
                continue
            px = 90 + i * 810 / max(count - 1, 1)
            py = y(value)
            path.append(f"{px:.2f},{py:.2f}")
            dot = "#d33000" if threshold and value > threshold else color
            parts.append(
                f'<circle cx="{px:.2f}" cy="{py:.2f}" r="2.4" fill="{dot}"><title>{escape(label)}・{i + 1} 分目　{value:,.3f}</title></circle>'
            )
        parts.append(
            f'<polyline stroke="{color}" stroke-width="1.3" fill="none" points="{" ".join(path)}"/>'
        )
    parts.append("</svg>" + "　".join(legend))
    return "".join(parts)


def render(data):
    total = data["total"]
    checks = data["checks"] or {}
    run = data["run"] or {}
    mins = data["minutes"]

    def ms(value):
        return None if value is None else value / 1000

    parts = [
        """<!doctype html><html lang="ja"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>IOTA 模擬連続運転</title><style>
body{font:16px/1.7 "Yu Gothic UI",sans-serif;max-width:960px;margin:40px auto;padding:0 4%;color:#173550;font-variant-numeric:tabular-nums}
h2{border-top:1px solid #abc;padding-top:14px}h3{margin-bottom:0}svg{display:block;width:100%;font-size:14px}
div{overflow:auto}table{width:100%;white-space:nowrap;border-collapse:collapse;font-size:14px}td,th{padding:.3rem .6rem;border-bottom:1px solid #d3dfe7;text-align:right}
td:first-child,th:first-child{text-align:left}th{background:#eef5f8}strong{color:#aa390a}summary{cursor:pointer}code{overflow-wrap:anywhere}</style><body>
<h1>IOTA　模擬連続運転</h1>"""
    ]
    auto = "自動検査通過・手動確認待ち" if checks.get("passed_8h") else "未合格"
    parts.append(
        f"<p>8時間判定　<strong>{auto}</strong>　計測範囲の自動判定　{escape(data['verdict'])}</p>"
    )
    parts.append(
        table(
            [
                "入力記録（秒分）",
                "予定（秒）",
                "観測成功",
                "完走",
                "終了コード",
                "終了印",
                "ログ分割回数",
            ],
            [
                [
                    data["seconds"],
                    run.get("seconds"),
                    total.get("observations") if run.get("start_us") else None,
                    run.get("completed"),
                    run.get("exit_code"),
                    data["finished"],
                    data["logs"].get("rotations"),
                ]
            ],
        )
    )
    parts.append(
        f"<p>{escape(run.get('start_utc', ''))}　{escape(run.get('platform', ''))}<br><code>{escape(run.get('sha256', ''))}</code></p>"
    )
    if not run.get("start_us"):
        parts.append(
            "<p>旧記録または開始待ち。生標本のない配信の通算分位点は表示しない。</p>"
        )
    if checks.get("failures"):
        parts.append(
            "<p><strong>" + escape(" / ".join(checks["failures"])) + "</strong></p>"
        )
    parts.append("<h2>全期間の遅延（ms）</h2>")
    stats = {"入力": total.get("input_us", {}), **total["streams"]}
    parts.append(
        table(
            [
                "対象",
                "標本数",
                "中央値",
                "p95",
                "p99",
                "最大",
                "毎分中央値の最大",
                "毎分 p95 の最大",
                "早期／欠落",
            ],
            [
                [
                    name,
                    r.get("n"),
                    *[
                        ms(r.get(k))
                        for k in (
                            "median",
                            "p95",
                            "p99",
                            "max",
                            "worst_median",
                            "worst_p95",
                        )
                    ],
                    r.get("early", r.get("missed")),
                ]
                for name, r in stats.items()
            ],
        )
    )
    parts.append(
        "<h2>時間帯別の推移</h2><p>破線は目標。各点にカーソルを合わせると値を確認できる。最終区間は1分未満の場合がある。</p>"
    )
    parts.append(
        plot(
            "予約入力 p99（ms）",
            [("入力", [ms(m.get("input_us", {}).get("p99")) for m in mins])],
            10,
        )
    )
    for prefix, label in (("video", "映像"), ("audio", "音声")):
        for key, title, limit in (("median", "中央値", 10), ("p95", "p95", 20)):
            parts.append(
                plot(
                    f"{label} {title}（ms）",
                    [
                        (
                            k,
                            [
                                ms(m["streams"].get(k, {}).get("worst_" + key))
                                for m in mins
                            ],
                        )
                        for k in stats
                        if k.startswith(prefix)
                    ],
                    limit,
                )
            )
    parts.append(
        plot(
            "メモリの最大値（MB）",
            [
                (label, [m[k][1] / 1e6 if k in m else None for m in mins])
                for k, label in (
                    ("rss_bytes", "ワーキングセット"),
                    ("private_bytes", "プライベート"),
                )
            ],
        )
    )
    parts.append(
        plot(
            "ハンドル数",
            [("最大", [m["handles"][1] if "handles" in m else None for m in mins])],
        )
    )
    parts.append(
        plot("CPU（論理コア相当）", [("平均", [m.get("cpu_cores") for m in mins])])
    )
    if data["trends"]:
        parts.append(
            table(
                ["完了した時間帯", "前半平均", "後半平均", "連続上昇"],
                [
                    [name, r["first_half"], r["last_half"], r["rising"]]
                    for name, r in data["trends"].items()
                ],
            )
        )

    def breakdown(windows, step):
        return table(
            [
                "区間",
                "入力 p99 (ms)",
                "最小余裕 (ms)",
                "観測 p95 (ms)",
                "CPU",
                "最大 RSS (MB)",
                "最大ハンドル",
                "所見",
            ],
            [
                [
                    m["start_s"] // step + 1,
                    ms(m.get("input_us", {}).get("p99")),
                    ms(m.get("min_margin_us")),
                    ms(m.get("observe_us", {}).get("p95")),
                    m.get("cpu_cores"),
                    m["rss_bytes"][1] / 1e6 if "rss_bytes" in m else None,
                    m.get("handles", [None, None])[1],
                    ", ".join(m["issues"]),
                ]
                for m in windows
            ],
        )

    parts.append("<h2>1時間ごとの結果</h2>" + breakdown(data["hours"], 3600))
    parts.append(
        "<h2>要確認の分</h2>" + breakdown([m for m in mins if m["issues"]], 60)
    )
    parts.append(
        "<details><summary>全区間を分単位で開く</summary>"
        + breakdown(mins, 60)
        + "</details>"
    )
    parts.append(
        "<p>終了印は記録処理の終了を示す。遅延の蓄積、資源の増加、音声欠落の原因、別試験でのログ整理は担当者が確認する。</p></body></html>"
    )
    return "".join(parts)
