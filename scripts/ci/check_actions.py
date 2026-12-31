"""Check action pins and run ShellCheck on composite Bash steps."""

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
