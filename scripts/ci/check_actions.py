"""Check action pins, composite Bash steps and CI job outcomes."""

import json
import re
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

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


def check_media():
    linux = Path("scripts/setup-ffmpeg-linux.sh").read_text()
    win = Path("scripts/setup-ffmpeg-win.ps1").read_text()
    mac = Path("scripts/ci/macos-ffmpeg.sh").read_text()
    action = Path(".github/actions/setup-ffmpeg/action.yml").read_text()
    sources = {}
    for row in Path("scripts/ci/media-sources.tsv").read_text().splitlines():
        target, name, url, digest = row.split("\t")
        if name in sources or not re.fullmatch("[a-f0-9]{64}", digest):
            raise SystemExit(f"Duplicate media archive or invalid SHA-256: {name}")
        sources[name] = url
        shared = name.startswith(("ffmpeg-", "svtav1-")) and name != "ffmpeg-builds.tar.gz"
        if shared and (target != "all" or name not in mac):
            raise SystemExit(f"Missing shared macOS source: {name}")

    tag = sources["ffmpeg-builds.tar.gz"].split("/")[-1]
    date = tag.split("-")
    stamp = "".join(date[1:4])
    build, version, revision, line = re.search(
        r'ARCHIVE_NAME="ffmpeg-(n(\d+\.\d+\.\d+)-\d+-g([a-f0-9]+))-linux64-gpl-shared-(\d+\.\d+)\.tar\.xz"',
        linux,
    ).groups()
    archive = f"ffmpeg-{revision}.tar.gz"
    if not (
        sources[archive].endswith("/" + revision)
        and archive in mac
        and f"FFmpeg-{revision}" in mac
        and "macos-gpl-${{ runner.arch }}-" + version + "-" in action
        and "n?" + re.escape(line) + r"\." in action
        and f'ffmpeg-{build}-win64-gpl-shared-{line}.zip"' in win
        and f'$Version = "{line}"' in win
        and version.startswith(line + ".")
    ):
        raise SystemExit("FFmpeg release, revision or platform pins disagree")
    for platform, script, field in [
        ("linux", linux, "ARCHIVE_SHA256"),
        ("win", win, "Sha256"),
    ]:
        sha = re.search(rf'{field}\s*=\s*"([a-f0-9]{{64}})"', script)[1]
        key = f"ffmpeg8-{platform}-gpl-{version}-{stamp}-{sha[:12]}"
        if f'"{tag}"' not in script or f"key: {key} " not in action:
            raise SystemExit(f"Check {platform} FFmpeg tag and cache key: {key}")


def check_ffmpeg_lookup():
    with TemporaryDirectory() as home:

        def install(name, version):
            directory = Path(home, name, "lib/pkgconfig")
            directory.mkdir(parents=True)
            (directory / "libavcodec.pc").write_text(
                f"Name: libavcodec\nDescription: fixture\nVersion: {version}\nprefix={name}\n"
            )
            return str(directory)

        system = install("system", "62.1")
        gpl = install("ffmpeg8-gpl", "62.2")

        def verify(path, expected, prefix=""):
            env = dict(HOME=home, PKG_CONFIG_LIBDIR=system,
                       PKG_CONFIG_PATH=path, FFMPEG8_PREFIX=prefix)
            for args in [["--variable=prefix", "libavcodec"], ["--kerframe-prefix"]]:
                result = subprocess.check_output(
                    ["scripts/pkg-config-ffmpeg8.sh", *args], env=env, text=True
                ).strip()
                if result != expected:
                    raise SystemExit(f"FFmpeg lookup selected {result}, expected {expected}")

        verify("", "ffmpeg8-gpl")
        local = ".local/share/kerframe/ffmpeg8"
        install(local, "62.3")
        verify(home, local)
        verify(install("other", "63.0"), local)
        verify(gpl, "ffmpeg8-gpl")
        verify(gpl, local, str(Path(home, local)))


check_media()
check_ffmpeg_lookup()
check_gate()
