"""Write a job-local nextest and GPU smoke summary."""

import json
import os
import xml.etree.ElementTree as ET
from pathlib import Path

with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as out:
    report = Path("target/nextest/ci/junit.xml")
    if report.exists():
        try:
            suites = ET.parse(report).getroot().findall("testsuite")
        except (ET.ParseError, OSError):
            print("Nextest JUnit report could not be parsed.", file=out)
        else:
            tests, failures, errors, skipped = (
                sum(int(s.get(field, "0")) for s in suites)
                for field in ("tests", "failures", "errors", "skipped")
            )
            print(
                "| Passed | Failed | Errors | Skipped |\n|---:|---:|---:|---:|",
                file=out,
            )
            print(
                f"| {tests - failures - errors - skipped} | {failures} | {errors} | {skipped} |",
                file=out,
            )

            cases = [
                (
                    float(case.get("time", "0")),
                    suite.get("name", ""),
                    case.get("name", ""),
                )
                for suite in suites
                for case in suite.findall("testcase")
            ]
            if cases:
                print("\n| Slowest tests | Seconds |\n|---|---:|", file=out)
                for seconds, suite, name in sorted(cases, reverse=True)[:10]:
                    print(f"| `{suite}::{name}` | {seconds:.3f} |", file=out)

    bench = Path(os.environ["RUNNER_TEMP"]) / "bench.json"
    if bench.exists() and bench.stat().st_size:
        try:
            data = json.loads(bench.read_text(encoding="utf-8-sig"))
        except (json.JSONDecodeError, OSError, UnicodeDecodeError):
            print("\nBenchmark output could not be parsed.", file=out)
        else:
            print("\nDebug smoke run on", data["backend"], file=out)
            print(
                "\n| Render | p50 (ms) | p95 (ms) | p99 (ms) |\n|---|---:|---:|---:|",
                file=out,
            )
            for row in data["results"]:
                times = row["render_total"]
                print(
                    f"| {row['width']}×{row['height']} | {times['p50_ms']:.2f} | "
                    f"{times['p95_ms']:.2f} | {times['p99_ms']:.2f} |",
                    file=out,
                )
