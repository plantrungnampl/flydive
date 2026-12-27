"""Measure FlyDive binary size and fresh-process --version latency, not GUI speed."""
import argparse
import json
import math
import os
import platform
from pathlib import Path
import statistics
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=20)
    args = parser.parse_args()
    if args.samples < 20:
        parser.error("at least 20 samples are required")
    binary = args.binary.resolve(strict=True)
    if not binary.is_file():
        parser.error("binary must be a file")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    # Do not read or send a configured model key: --version exits in the CLI parser.
    version = subprocess.run([str(binary), "--version"], check=True,
                             capture_output=True, text=True, timeout=10).stdout.strip()
    samples = []
    for _ in range(args.samples):
        start = time.perf_counter_ns()
        completed = subprocess.run([str(binary), "--version"], check=True,
                                   capture_output=True, text=True, timeout=10)
        samples.append((time.perf_counter_ns() - start) / 1_000_000)
        if completed.stdout.strip() != version:
            raise RuntimeError("version changed between samples")
    result = {
        "scope": "new process --version latency; no GUI or model inference",
        "cache": "warm filesystem after one untimed invocation; fresh process per sample",
        "commit": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "version": version,
        "host": {
            "system": platform.platform(),
            "machine": platform.machine(),
            "processor": platform.processor() or os.getenv("PROCESSOR_IDENTIFIER", ""),
            "logical_cpus": os.cpu_count(),
            "ci_runner": os.getenv("RUNNER_NAME"),
            "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        },
        "binary_bytes": binary.stat().st_size,
        "samples_ms": samples,
        "median_ms": statistics.median(samples),
        "p95_ms": sorted(samples)[math.ceil(len(samples) * .95) - 1],
        "failures": 0,
    }
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
