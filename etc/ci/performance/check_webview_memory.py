# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""在 macOS 上跟踪新增轻量标签页的内存预算，并报告独立视图和大页面的占用。"""

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

BUDGET = 10_000_000


def measure(binary, shared, width, height, rows, count):
    env = os.environ.copy()
    env.pop("VIEW_MAX_BYTES", None)
    env.update(
        VIEW_SHARED=str(int(shared)),
        VIEW_WIDTH=str(width),
        VIEW_HEIGHT=str(height),
        VIEW_ROWS=str(rows),
        VIEW_COUNT=str(count),
        VIEW_CYCLES="1",
    )
    result = subprocess.run(
        [binary, "--ignored", "--nocapture", "--exact", "webview_footprint"],
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    points = re.findall(r"^FOOTPRINT paint (\d+) (\d+)$", result.stdout, re.MULTILINE)
    if result.returncode or [int(index) for index, _ in points] != list(range(1, count + 1)):
        raise RuntimeError(f"WebView 采样不完整\n{result.stdout[-1500:]}\n{result.stderr[-1000:]}")
    painted = [int(value) for _, value in points]
    deltas = [current - previous for previous, current in zip(painted, painted[1:])]
    exceeded = [
        {"page": page, "delta_bytes": delta, "excess_bytes": delta - BUDGET}
        for page, delta in enumerate(deltas, 2)
        if delta > BUDGET
    ]
    return {"paint_bytes": painted, "deltas_bytes": deltas, "over_budget": exceeded}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("servo", type=Path, help="rendering_probe 测试可执行文件")
    parser.add_argument("--runs", type=int, default=3)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs 必须为正数")
    cases = []
    failed = False
    # 只有共享绘图上下文的轻量页参与预算断言，其他场景同样逐页报告超标。
    for shared, width, height, rows, count in (
        (True, 800, 360, 0, 6),
        (True, 800, 360, 100, 6),
        (True, 1280, 720, 0, 6),
        (False, 800, 360, 0, 6),
        (True, 800, 360, 2000, 3),
    ):
        enforced = shared and rows <= 100
        samples = [measure(args.servo.resolve(), shared, width, height, rows, count) for _ in range(args.runs)]
        maximum = max(max(run["deltas_bytes"]) for run in samples)
        failed |= enforced and maximum > BUDGET
        cases.append(
            dict(
                shared=shared,
                width=width,
                height=height,
                rows=rows,
                enforced=enforced,
                max_delta_bytes=maximum,
                samples=samples,
            )
        )
    print(json.dumps({"budget_bytes": BUDGET, "passed": not failed, "cases": cases}, indent=2))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
