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
    workflow = yaml.safe_load(
        Path(".github/workflows/ci.yml").read_text(encoding="utf-8")
    )
    gate = workflow["jobs"]["ci-gate"]["steps"][0]["run"]
    static = {"static-checks"}
    workspace = static | {"workspace", "windows-clippy", "msrv"}
    full = workspace | {"dist"}

    for event, draft, code, package, required in [
        ("push", False, True, False, full),
        ("push", False, True, True, full),
        ("push", False, False, False, set()),
        ("workflow_dispatch", False, True, True, full),
        ("pull_request", False, True, False, workspace),
        ("pull_request", False, True, True, full),
        ("pull_request", True, True, False, static),
        ("pull_request", True, True, True, static),
        ("pull_request", True, False, False, set()),
    ]:
        outputs = {"code": json.dumps(code), "package": json.dumps(package)}
        jobs = {"changes": {"result": "success", "outputs": outputs}}
        for name in full:
            jobs[name] = {"result": "success" if name in required else "skipped"}

        def verify(expected):
            run = subprocess.run(
                ["bash", "-ec", gate],
                env={
                    "EVENT": event,
                    "DRAFT": json.dumps(draft),
                    "JOBS": json.dumps(jobs),
                },
                stdout=subprocess.DEVNULL,
            )
            if run.returncode != expected:
                raise SystemExit(
                    f"ci-gate returned {run.returncode} for {event} draft={draft} {jobs}"
                )

        verify(0)
        for job in jobs.values():
            valid = job["result"]
            for invalid in {"success", "skipped", "failure", "cancelled"} - {valid}:
                job["result"] = invalid
                verify(1)
            job["result"] = valid


check_gate()
