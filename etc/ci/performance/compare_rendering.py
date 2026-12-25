# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""用同一脚本比对本机 Chrome 和 Servo 的渲染结果，分别统计 Servo 两种配置的耗时。"""

import argparse
import html
import json
import re
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path


def run(command, marker):
    result = subprocess.run(command, capture_output=True, text=True, timeout=90)
    match = re.search(marker + r"=([^<\n]+)", result.stdout)
    if result.returncode or not match:
        raise RuntimeError(f"未获得 {marker} 结果\n{result.stdout[-1000:]}\n{result.stderr[-1000:]}")
    return json.loads(html.unescape(match[1])), result.stderr


def chrome_checks(binary):
    script = Path(__file__).with_name("rendering_probe.js").read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory() as directory:
        page = Path(directory) / "probe.html"
        page.write_text(
            f'<!doctype html><body><script>const result =\n{script};document.body.textContent="CHROME_PROBE="+result;</script>',
            encoding="utf-8",
        )
        result, _ = run(
            [
                binary,
                "--headless",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                f"--user-data-dir={directory}/profile",
                "--dump-dom",
                page.as_uri(),
            ],
            "CHROME_PROBE",
        )
        return result["checks"]


def measure(binary, mode):
    command = [binary.resolve(), "--ignored", "--nocapture", "--exact", mode]
    if sys.platform == "darwin":
        command = ["/usr/bin/time", "-l", *command]
    result, log = run(command, "SERVO_PROBE")
    if footprint := re.search(r"(\d+)\s+peak memory footprint", log):
        result["timings"]["peak_mib"] = int(footprint[1]) / 2**20
    if cpu := re.search(r"([\d.]+) user\s+([\d.]+) sys", log):
        result["timings"]["cpu_ms"] = (float(cpu[1]) + float(cpu[2])) * 1000
    return result


def summarize(samples, reference):
    checks = samples[0]["checks"]
    if any(sample["checks"] != checks for sample in samples):
        raise RuntimeError("不同轮次的渲染结果不一致")
    medians = {
        key: round(statistics.median(sample["timings"][key] for sample in samples), 3) for key in samples[0]["timings"]
    }
    differences = {k: checks.get(k) for k in reference.keys() | checks.keys() if checks.get(k) != reference.get(k)}
    return {"differences": differences, "median": medians, "samples": [sample["timings"] for sample in samples]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("servo", type=Path, help="rendering_probe 测试可执行文件")
    parser.add_argument("--baseline", type=Path, help="包含同一脚本的旧版测试可执行文件")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--chrome", default="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs 必须为正数")
    reference = chrome_checks(args.chrome)
    version = subprocess.check_output([args.chrome, "--version"], text=True, timeout=15).strip()
    report = {"chrome": version, "checks": reference}
    binaries = {"servo": args.servo}
    if args.baseline:
        binaries["baseline"] = args.baseline
    for mode in ("default_css", "extended_css"):
        samples = {name: [] for name in binaries}
        for index in range(args.runs):
            for name in binaries if index % 2 else reversed(binaries):
                samples[name].append(measure(binaries[name], mode))
        report[mode] = {name: summarize(group, reference) for name, group in samples.items()}
    print(json.dumps(report, indent=2, sort_keys=True))
    return int(bool(report["extended_css"]["servo"]["differences"]))


if __name__ == "__main__":
    sys.exit(main())
