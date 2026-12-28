"""Build live or final reports from local mock traces. Never launch a server."""

import argparse
import json
import math
import struct
import sys
from collections import Counter
from itertools import pairwise
from pathlib import Path

from soak import expected_formats, summary

READERS = {"video0": 60, "video2": 60, "audio1": 100, "audio3": 100}


def rows(path, live=False):
    if not path.exists():
        return []
    with path.open(encoding="utf8") as f:
        return [json.loads(line) for line in f if not live or line.endswith("\n")]


def quantiles(counts):
    # An exact microsecond histogram avoids sorting millions of Python objects.
    n = counts.total()
    targets = iter(
        (k, math.ceil(n * p))
        for k, p in (("median", 0.5), ("p95", 0.95), ("p99", 0.99), ("max", 1))
    )
    key, rank = next(targets)
    result = {}
    seen = 0
    for value in sorted(counts):
        seen += counts[value]
        while seen >= rank:
            result[key] = value
            key, rank = next(targets, (None, n + 1))
    return result


def load_stream(root, name, run, live, missing):
    traces = rows(root / (name + ".jsonl"), live)
    samples = root / (name + ".i64")
    if not samples.exists():
        if run:
            missing.add(name + " samples")
        return traces
    with samples.open("rb") as raw:
        for row in traces:
            n = row["n"]
            if not 0 < n <= 100_000:
                missing.add(name + " count")
                break
            data = raw.read(8 * n)
            if len(data) != 8 * n:
                missing.add(name + " truncated")
                break
            delays = list(struct.unpack(f"<{n}q", data))
            if any(row.get(key) != value for key, value in summary(delays).items()):
                missing.add(name + " statistics")
            row["hist"] = Counter(delays)
        if not live and raw.read(1):
            missing.add(name + " excess samples")
    return traces


def stream_stats(samples):
    stats = {
        "windows": len(samples),
        "n": sum(r["n"] for r in samples),
        "missed": sum(r["missed"] for r in samples),
        "max_gap_us": max(
            (r["max_gap_us"] for r in samples if "max_gap_us" in r), default=None
        ),
        **{
            "worst_" + key: max(r[key] for r in samples)
            for key in ("median", "p95", "p99", "max")
        },
    }
    if all("hist" in r for r in samples):
        counts = Counter()
        for r in samples:
            counts.update(r["hist"])
        stats.update(quantiles(counts))
    return stats


def section(start, end, inputs, streams, run):
    values = inputs[start:end]
    section_streams = {
        name: stream_stats(data[start // 60 : (end + 59) // 60])
        for name, data in streams.items()
        if start // 60 < len(data)
    }
    result = {"start_s": start, "streams": section_streams, "issues": []}
    if values:
        base = inputs[start - 1] if start else (run or {}).get("baseline", {})
        seconds = (
            values[-1].get("at_us", 0)
            - base.get("at_us", (run or {}).get("start_us", 0))
        ) / 1e6
        observed = [r["observe_us"] for r in values if "observe_us" in r]
        result.update(
            input_us=summary([t for r in values for t in r["delays"]]),
            min_margin_us=min(r["margin"] for r in values),
            margin_us=summary([r["margin"] for r in values]),
            observations=len(observed) if observed else None,
            observe_us=summary(observed),
            cpu_cores=round(
                (values[-1]["cpu_s"] - base.get("cpu_s", 0))
                / (seconds if seconds > 0 else len(values)),
                4,
            ),
        )
        for key, label in [
            ("rss", "rss_bytes"),
            ("private_bytes", "private_bytes"),
            ("handles", "handles"),
        ]:
            if all(key in r for r in values):
                data = [r[key] for r in values]
                result[label] = [min(data), max(data), data[-1]]
    return result


def check_stream(name, trace, seconds, missing):
    hz = READERS[name]
    last = None
    if len(trace) != math.ceil(seconds / 60):
        missing.add(name + " coverage")
    for i, r in enumerate(trace):
        end = min((i + 1) * 60, seconds)
        elapsed = r["s"] - (last["s"] if last else 0)
        first = r.get("first_seq", -1)
        before = last["seq"] + 1 if last else first
        expected = elapsed * hz
        # One second of boundary slack; check count against measured duration too.
        if not (
            end <= r["s"] < end + 1
            and elapsed > 0
            and r["n"] > 0
            and before >= 0
            and before <= first <= r["seq"]
            and r["seq"] - first + 1 >= r["n"]
            and r["missed"] >= 0
            and r["seq"] - before + 1 == r["n"] + r["missed"]
            and abs(r["n"] + r["missed"] - expected) <= max(3, expected * 0.01)
            and r.get("max_gap_us", 0) > 0
        ):
            missing.add(name + " coverage")
        last = r


def check_inputs(run, inputs, missing, failed):
    start = run.get("start_us", 0)
    end = run.get("end_us", 0)
    seconds = run["seconds"]
    if not start or end - start < seconds * 1000000 or seconds <= 0:
        missing.add("elapsed")
    if len(inputs) != seconds:
        missing.add("input coverage")
    ids = set()
    observations = set()
    previous = start
    previous_image = 0
    for i, r in enumerate(inputs):
        due = r.get("due_us", 0)
        sent = r.get("sent_us", [])
        stamp = r.get("at_us", 0)
        if not (
            r["s"] == i
            and len(sent) == 2
            and r["delays"] == [sent[0] - due, sent[1] - due - 50000]
            and start + i * 1000000 <= due - 200000 < start + (i + 1) * 1000000
            and previous < stamp <= end
            and sent[0] <= sent[1] <= stamp
            and r.get("request_id")
            and r["request_id"] not in ids
        ):
            missing.add("input coverage")
        previous = stamp
        ids.add(r.get("request_id"))
        if not (
            r.get("observation_id")
            and r["observation_id"] not in observations
            and previous_image < r.get("image_us", 0) <= stamp
            and 0 <= r.get("observe_us", -1) <= stamp - (due - r["margin"])
        ):
            missing.add("observation coverage")
        observations.add(r.get("observation_id"))
        previous_image = r.get("image_us", 0)
        if not 0 < r["margin"] <= 200_000:
            missing.add("input margin")
        if any(v < 0 for v in r["delays"]):
            failed.add("early input")
        if not (r.get("private_bytes", 0) > 0 and r["rss"] > 0 and r["handles"] > 0):
            missing.add("resources")


def log_checks(root, run, missing, failed):
    folders = list((root / "logs").glob("iota-*"))
    if len(folders) != 1 or not folders[0].name.endswith("-" + str(run.get("pid"))):
        missing.add("run directory")
        return {}
    folder = folders[0]
    if not (folder / ".finished").is_file():
        missing.add("missing .finished")
    parts = sorted(int(p.name.split(".")[1]) for p in folder.glob("access.*.jsonl"))
    paths = [folder / f"access.{i}.jsonl" for i in parts] + [folder / "access.jsonl"]
    sizes = [p.stat().st_size if p.is_file() else 0 for p in paths]
    needed = 3 if run["seconds"] >= 28800 else 1
    if not (
        needed <= len(paths) <= 3
        and all(0 < n <= 65536 for n in sizes)
        and (not parts or parts == list(range(max(1, parts[-1] - 1), parts[-1] + 1)))
    ):
        failed.add("log rotation")
    for i, path in enumerate(paths):
        if not path.is_file():
            missing.add("access")
            continue
        if i:
            with path.open("rb") as f:
                if sizes[i - 1] + len(f.readline()) <= 65536:
                    failed.add("log rotation")
        records = rows(path)
        if (
            path == paths[-1]
            and records
            and records[-1]["data"]["value"]["path"] != "/api/v1/status"
        ):
            failed.add("last access")
        if not records or any(
            r["data"]["kind"] != "access" or r["data"]["value"]["status"] != 200
            for r in records
        ):
            failed.add("access")
    diagnostics = rows(folder / "diagnostics.jsonl")
    stderr = root / "stderr.txt"
    if (
        not stderr.is_file()
        or not diagnostics
        or diagnostics[-1]["data"]["message"] != "shutdown"
    ):
        missing.add("shutdown records")
    console = (
        stderr.read_text(encoding="utf8", errors="replace").splitlines()
        if stderr.is_file()
        else []
    )
    if (
        any(
            line.startswith(
                ("cleanup:", "access:", "diagnostics:", "events:", "images:", "[error]")
            )
            for line in console
        )
        or run.get("recording_errors")
        or any(r["data"]["level"] == "error" for r in diagnostics)
    ):
        failed.add("recording or server error")
    return {
        "files": dict(zip([p.name for p in paths], sizes, strict=True)),
        "rotations": parts[-1] if parts else 0,
    }


def timing(window):
    findings = []
    stats = window.get("input_us", {})
    for field, limit in (("median", 2000), ("p95", 5000), ("p99", 10000)):
        if stats.get(field, 0) > limit:
            findings.append("input " + field)
    if stats.get("early"):
        findings.append("early input")
    for name, stats in window["streams"].items():
        if stats["worst_median"] > 10000 or stats["worst_p95"] > 20000:
            findings.append(name + " timing")
        if (stats["max_gap_us"] or 0) > 1_000_000:
            findings.append(name + " receive gap")
        if stats["missed"]:
            findings.append(name + " missed")
    for key in ("rss_bytes", "private_bytes"):
        if window.get(key, [0, 0])[1] > 1_000_000_000:
            findings.append(key + " > 1 GB")
    return findings


def trends(hours, duration):
    # A monotonic trend is a prompt for inspection, not a leak threshold.
    full = hours[: duration // 3600]
    if len(full) < 2:
        return {}
    columns = {
        "CPU (cores)": [h["cpu_cores"] for h in full],
        "input p99 (us)": [h["input_us"].get("p99") for h in full],
    }
    for k in ("rss_bytes", "private_bytes", "handles"):
        columns[k + " min"] = [h.get(k, [None])[0] for h in full]
    for k in READERS:
        for stat in ("median", "p95"):
            columns[k + " " + stat + " (us)"] = [
                h["streams"].get(k, {}).get(stat) for h in full
            ]
    result = {}
    for name, values in columns.items():
        if None in values:
            continue
        half = len(values) // 2
        result[name] = {
            "first_half": sum(values[:half]) / half,
            "last_half": sum(values[-half:]) / half,
            "rising": len(values) >= 3 and all(a < b for a, b in pairwise(values)),
        }
    return result


def report(root):
    path = root / "run.json"
    run = json.loads(path.read_text()) if path.is_file() else None
    live = not run or run["exit_code"] is None
    missing, failed, review = set(), set(), set()
    inputs = rows(root / "input.jsonl", live)
    streams = {k: load_stream(root, k, run, live, missing) for k in READERS}
    length = max(len(inputs), max((len(v) - 1) * 60 + 1 for v in streams.values()), 0)

    def periods(step):
        return [
            section(i, min(i + step, length), inputs, streams, run)
            for i in range(0, length, step)
        ]

    total = section(0, length, inputs, streams, run)
    minutes, hours = periods(60), periods(3600)
    for window in [*minutes, *hours, total]:
        window["issues"] = timing(window)
        review.update(window["issues"])
    changes = trends(hours, len(inputs))
    for name, change in changes.items():
        if change["rising"]:
            review.add(name + " rising")
    logs = {}
    if live:
        missing.add("in progress or legacy")
    else:
        if not run["completed"]:
            missing.add("incomplete")
        if run["exit_code"] != 0:
            failed.add("exit_code")
        if (
            not expected_formats(run.get("video", {}), run.get("audio", {}))
            or len(run.get("sha256", "")) != 64
        ):
            missing.add("test conditions")
        check_inputs(run, inputs, missing, failed)
        for name, trace in streams.items():
            check_stream(name, trace, run["seconds"], missing)
            if any(r["early"] for r in trace):
                missing.add(name + " negative delay")
            if (
                trace
                and trace[-1]["s"] * 1e6
                > run.get("end_us", 0) - run.get("start_us", 0) + 1
            ):
                missing.add(name + " duration")
        logs = log_checks(root, run, missing, failed)
    review -= failed
    failures = sorted(missing | failed | review)
    passed = not failures
    checks = {
        "passed": passed,
        "passed_8h": passed and run["seconds"] >= 28800,
        "failures": failures,
        "missing": sorted(missing),
        "failed": sorted(failed),
        "review": sorted(review),
    }
    verdict = (
        "incomplete"
        if missing
        else "failed"
        if failed
        else "review_required"
        if review
        else "passed"
    )
    return {
        "seconds": len(inputs),
        "total": total,
        "minutes": minutes,
        "hours": hours,
        "run": run,
        "finished": any((root / "logs").glob("*/.finished")),
        "logs": logs,
        "verdict": verdict,
        "trends": changes,
        "checks": checks if run else None,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--html", type=Path, help="Write a standalone local report")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--check-8h", action="store_true")
    args = parser.parse_args()
    if not args.root.is_dir():
        parser.error("Expected a soak run directory.")
    data = report(args.root)
    if args.html:
        from soak_html import render

        args.html.write_text(render(data), encoding="utf8")
    print(json.dumps(data, indent=2))
    if args.check or args.check_8h:
        key = "passed_8h" if args.check_8h else "passed"
        if not data["checks"] or not data["checks"][key]:
            sys.exit(1)
