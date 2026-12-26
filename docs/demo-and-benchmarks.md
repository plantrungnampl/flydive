# FlyDive demo and benchmark plan

FlyDive is an independent fork of [DeskDive](https://github.com/lymvista/DeskDive).
Older DeskDive recordings and measurements are upstream reference material, not evidence of current FlyDive performance. The architecture illustration is a conceptual diagram based on FlyDive's current [architecture guide](architecture.md).

## Demo recording (pending)

Use a clean desktop profile, a locally saved spreadsheet with fictional data, and a configured model the operator has approved. Do not open real work files, account pages, private messages, or API keys during recording.

| Order | Warehouse | Production | KO |
| --- | --- | --- | --- |
| D-101 | North | Done | Open |
| D-102 | North | Done | Closed |
| D-103 | North | Done | Open |
| D-104 | South | Running | Open |
| D-105 | South | Done | Open |
| D-106 | North | Done | Open |
| D-107 | South | Done | Closed |
| D-108 | North | Running | Closed |

1. Start FlyDive from the exact build being demonstrated. Record commit, OS and model configuration without credentials. Confirm Stop works.
2. Ask: “Find completed production orders with open KOs. Create an Exceptions sheet and chart showing the count by warehouse. Keep the original data unchanged.”
3. Wait before issuing the next voice instruction. Expected output: four orders (North: 3; South: 1), with source data unchanged.
4. Capture the successful session using the local recording commands in the [CLI guide](cli-and-tui.md). Review the recording for private data before creating a GIF. Label the published recording with the platform and model; do not present mock responses as real inference.

Changing the request while it runs and physical takeover are separate tests. Demonstrate them only after validating them on the exact build and backend. Do not imply that passing CI establishes live voice, takeover or auto-resume.

## Benchmark results

| Metric | Windows CI release |
| --- | ---: |
| Unpacked executable size | 18,742,272 bytes (17.87 MiB) |
| Fresh-process `--version` median | 13.86 ms |
| Fresh-process `--version` p95 | 16.14 ms |
| Samples / failures | 20 / 0 |

![20 measured CLI startup trials](../assets/flydive-windows-cli-benchmark.svg)

Measured on December 26, 2026 on GitHub's Windows Server 2025 AMD64 runner (4 logical CPUs, Rust 1.101.0). The PR head was `d657b0ba026a7292d4336e1fdaa7513aa4e70ac0`; the workflow checked out the synthetic merge commit `d05de8c8e364ba27db0e4694114466123da5f7e0` into base `532a3df33e46d607bfd09658d6c27b747aea49c2`. Build command: `cargo build --release --locked --bin flydive`. One untimed invocation warmed the filesystem before 20 timed fresh processes. The raw result below is copied from the JSON printed by the measurement job; its matching JSON artifact was uploaded successfully.

[Workflow run](https://github.com/plantrungnampl/flydive/actions/runs/51971509721) · [measurement job transcript](https://github.com/plantrungnampl/flydive/actions/runs/51971509721/job/160687257472) · [original JSON artifact](https://github.com/plantrungnampl/flydive/actions/runs/51971509721/artifacts/17921576943) · [retained raw JSON](benchmarks/windows-ci-cli-2026-12-26.json).

There is no measured GUI, capture, live inference or Skydive comparison yet.

The **FlyDive release measurements** GitHub Actions workflow builds the Windows release binary and records its byte size and 20 separate `--version` calls using `scripts/measure-release.py`. Its JSON artifact records the exact commit, host, compiler, raw samples, median and p95. These are fresh-process timings on a runner with a warmed file cache, not physical desktop startup or GUI/inference performance.

Before recording desktop metrics:

- Build the pinned FlyDive commit in release mode; record the SHA, Rust version, OS, hardware, resolution, display backend, and build flags.
- Use a separate configuration and desktop profile. For local or scripted endpoints, verify no metered provider or external upload is configured.
- Measure binary byte size, cold CLI startup (at least 20 launches), and native screen capture latency. Measure end-to-end model tasks separately, reporting the exact model and workload.
- The native `flydive bench --output runs/local` command writes `samples.jsonl`, `summary.json` and `summary.csv`. It can call configured models. Only run it with approved local endpoints or explicitly authorized provider use. `--gui` moves the pointer and draws on the display; use disposable test data and an isolated desktop.
- Report raw samples, median and p95, failures and skipped cases. A mock provider test measures the local path, not live inference. Do not compare with Skydive without measuring the same task and conditions on both systems.

See [historical upstream data](benchmarks.md) for reference methodology, not for FlyDive's own scores.
