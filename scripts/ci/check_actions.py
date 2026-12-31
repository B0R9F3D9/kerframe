"""Check action pins, composite Bash steps and CI job outcomes."""

import json
import re
import subprocess
from pathlib import Path

import yaml


def check_pins(path, node):
    if isinstance(node, list):
        for item in node:
            check_pins(path, item)
    elif isinstance(node, dict):
        for key, value in node.items():
            if key == "uses":
                if not isinstance(value, str) or not (
                    value.startswith("./") or re.fullmatch(r".+@[0-9a-f]{40}", value)
                ):
                    raise SystemExit(f"{path}: unpinned action {value}")
            else:
                check_pins(path, value)


for path in Path(".github").rglob("*"):
    if path.suffix not in {".yml", ".yaml"} or not path.is_file():
        continue
    data = yaml.safe_load(path.read_text(encoding="utf-8"))
    check_pins(path, data)
    if path.stem != "action" or data["runs"]["using"] != "composite":
        continue
    for step in data["runs"]["steps"]:
        if step.get("shell") == "bash":
            subprocess.run(
                ["shellcheck", "-s", "bash", "-"],
                input=step["run"],
                text=True,
                check=True,
            )


def check_gate():
    workflow = yaml.safe_load(Path(".github/workflows/ci.yml").read_text(encoding="utf-8"))
    gate = workflow["jobs"]["ci-gate"]["steps"][0]["run"]
    for event, code, package, dist, static, expected in [
        ("push", "true", "true", "success", "success", 0),
        ("pull_request", "true", "false", "skipped", "success", 0),
        ("pull_request", "true", "true", "skipped", "success", 1),
        ("push", "false", "false", "skipped", "skipped", 0),
        ("push", "true", "true", "success", "failure", 1),
        ("push", "false", "false", "skipped", "failure", 1),
    ]:
        result = "success" if code == "true" else "skipped"
        jobs = {
            "changes": {"result": "success", "outputs": {"code": code, "package": package}},
            "static-checks": {"result": static},
            "workspace": {"result": result},
            "msrv": {"result": result},
            "dist": {"result": dist},
        }
        run = subprocess.run(
            ["bash", "-ec", gate],
            env={"EVENT": event, "JOBS": json.dumps(jobs)},
            stdout=subprocess.DEVNULL,
        )
        if run.returncode != expected:
            raise SystemExit(f"ci-gate returned {run.returncode} for {event} {jobs}")


check_gate()
