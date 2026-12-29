<div align="center">

# FlyDive

**Native Rust open-source desktop control for Linux, macOS, and Windows.**
**Any model. One native binary. Instant physical takeover and local confirmation.**

<sub>FlyDive is an independent fork of <a href="https://github.com/lymvista/DeskDive">DeskDive</a>.</sub>

<p>
  English |
  <a href="README.zh-CN.md">简体中文</a> |
  <a href="docs/i18n/README.ja.md">日本語</a> |
  <a href="docs/i18n/README.ko.md">한국어</a> |
  <a href="docs/i18n/README.es.md">Español</a> |
  <a href="docs/i18n/README.pt-BR.md">Português</a> |
  <a href="docs/i18n/README.ru.md">Русский</a>
</p>

<p>
  <a href="LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="skills/flydive/SKILL.md"><img alt="Works with Claude Code, Codex, OpenCode, Cursor" src="https://img.shields.io/badge/works%20with-Claude%20Code%20|%20Codex%20|%20OpenCode%20|%20Cursor-111214?style=flat-square"></a>
</p>

</div>

A FlyDive-recorded demo is not yet available. See the [demo and benchmark plan](docs/demo-and-benchmarks.md).

FlyDive gives any AI model (or existing coding agent) low-latency screen observation, pointer/keyboard control, and click-through overlays with no Electron shell and no CUDA requirement. Physical mouse or keyboard input pauses execution immediately, and risky actions wait for a local `Confirm` click that external MCP clients cannot approve or bypass.

---

## Install

### Set up with your coding agent

Paste this into Claude Code, Codex, OpenCode, or Cursor (or add the skill directly with `npx skills add plantrungnampl/flydive`):

```text
Read https://raw.githubusercontent.com/plantrungnampl/flydive/main/skills/flydive/SKILL.md and set up FlyDive for me. Install the binary, run `flydive doctor --json`, and register it with `flydive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### Install directly

```sh
# Linux or macOS (Linux release archives include Wayland support)
curl -fsSL https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.sh | sh

# From source (Rust 1.89+; add --features wayland on Linux)
cargo install --locked --git https://github.com/plantrungnampl/flydive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.ps1 | iex
```

FlyDive has no prebuilt release yet. Until one appears on [GitHub Releases](https://github.com/plantrungnampl/flydive/releases), the install scripts and download links below do not work: build from source instead. When a release exists, verify downloads against its `SHA256SUMS`. Each release starts with the Windows archive; the Linux and macOS archives are added once they are built.

<details>
<summary>Direct release downloads and first-run platform notes</summary>

| Platform | Archive (`SHA256SUMS` alongside) | Target triple |
| --- | --- | --- |
| Windows x64 | [`flydive-x86_64-pc-windows-msvc.zip`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`flydive-aarch64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`flydive-x86_64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`flydive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`flydive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: The install script adds `%LOCALAPPDATA%\FlyDive\bin` to your user `PATH`. Binaries are not Authenticode-signed yet. Verify against [`SHA256SUMS`](https://github.com/plantrungnampl/flydive/releases/latest/download/SHA256SUMS) and click **More info -> Run anyway** if SmartScreen prompts. [Smart App Control](https://support.microsoft.com/windows/smart-app-control-faq-285ea03d-fa88-4d56-882e-6698afdb7003), on by default on many Windows 11 PCs, can block unsigned apps and has no per-app exception. If it blocks FlyDive, FlyDive runs only with Smart App Control turned off, which lowers protection for every app.
- **macOS**: Clear quarantine (`xattr -d com.apple.quarantine "$(command -v flydive)"`) after checking `SHA256SUMS`, then grant Screen Recording, Accessibility and Input Monitoring. See [docs/macos.md](docs/macos.md).
- **Linux X11 / Wayland**: Release archives include `--features wayland` and target `GLIBC 2.39` (Ubuntu 24.04). KDE Plasma users should run `flydive register` once. See [docs/wayland.md](docs/wayland.md).

</details>

---

## Usage

| Mode | Start command | Description |
| --- | --- | --- |
| **Standalone** | `flydive ui`<br>`flydive run --text-only` | 3-step first-run wizard, 8 UI languages (incl. German & Russian), 4-view terminal console (`Live`, `Models`, `Activity`, `System`), optional local screen recording, voice or text sessions. |
| **Coding agent MCP** | `flydive connect claude-code`<br><sub>Also: `codex`, `opencode`, `cursor`, `antigravity`, `github-copilot`</sub> | Registers `flydive mcp` without changing existing providers (6 tools: `desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`, `session_resume`, `session_stop`). |
| **CLI &amp; local ACP** | `flydive doctor --json`<br>`flydive uplink list` | 19 commands with `--json` (`provider`, `credential`, `daemon`, `session`, `record`, `memory`, `usage`, `history`) plus local ACP uplinks for `qwen`, `gemini`, `claude-agent-acp`, `codex-acp`, and `qodercli`. |

Full walkthroughs and examples live in [docs/cli-and-tui.md](docs/cli-and-tui.md) and [docs/configuration.md](docs/configuration.md). To inspect your machine without API keys, run `flydive doctor --json` or `flydive self-check`.

---

## Architecture

![FlyDive architecture diagram](assets/flydive-architecture.svg)

FlyDive is split into four layers: entry points (`ui`, `cli`, `mcp`, `uplink`, native HUD/tray), a single-writer resident daemon with local safety gating, a 5-role inference router (`Speech`, `Brain`, `Decide`, `Motor`, `Verify`, where only `Brain` is required and default motor/verify run with zero CUDA), and four unified desktop backends (`X11`, `Wayland`, `macOS`, `Windows`). See [docs/architecture.md](docs/architecture.md) and the [v0.4.0 architecture note](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/).

---

## Safety and data boundary

- **Physical takeover**: Moving your mouse past deadband or pressing any key pauses automation immediately and releases held inputs. On Windows, FlyDive can use [a pointer of its own](docs/windows.md#pointer-of-its-own) instead of yours (`[control] pointer = "virtual"`). Moving yours then pauses it only while it holds a button or borrows your pointer.
- **Instant stop**: Double `Escape` or clicking HUD `Stop` halts the session right away.
- **Local `Confirm` gate**: Risky actions pause until you click `Confirm` on the local desktop overlay. MCP callers and synthetic events cannot approve it. When a Wayland pointer backend cannot verify physical input origin, confirmation cards return `Unavailable`.
- **HUD exclusion**: FlyDive omits its own floating overlay from screenshot frames.

| Mode | Data leaving the machine | Destination |
| --- | --- | --- |
| `doctor` / `self-check` / `bench` | None (TCP check only for configured endpoints) | Local machine |
| Local `Ollama` + Whisper + `direct` / `os` | None | `127.0.0.1` / your LAN |
| Turn-based API (`DeepSeek`, OpenAI-compat, Anthropic) | HUD-excluded screenshots + prompt text | Configured endpoint |
| Live voice + screen (`Gemini 4 Live`, `Qwen Omni`) | Microphone audio + periodic frames | Configured realtime API |

---

## FlyDive vs OpenAI Skydive

| Dimension | FlyDive | OpenAI Skydive |
| --- | --- | --- |
| **License** | `MIT OR Apache-2.0` | Proprietary |
| **Models** | Any model across 5 swappable roles | OpenAI models only |
| **Platforms** | Linux (X11 &amp; Wayland), macOS, Windows | macOS &amp; Windows ChatGPT app (no Linux) |
| **Distribution &amp; cost** | A single native Rust binary; local models or your own API keys | ChatGPT Pro (`$100–$500/mo`) or Business Premium (`$125/mo`); Plus / Business Standard 1 hr/wk promo until Jan 2, 2027 |
| **Interfaces** | TUI (8 languages), 19-command CLI (`--json`), MCP, local ACP | Consumer desktop UI |

*Comparison details as of December 20, 2026.*

---

## Platform verification

![FlyDive Windows CI release measurements](assets/flydive-windows-cli-benchmark.svg)

**First independent measurement:** Windows CI release binary: **17.87 MiB**; `flydive --version` median **13.86 ms**, p95 **16.14 ms** (20 fresh processes, warm filesystem, zero failures). This measures CLI startup only, not the GUI, capture, live inference or performance relative to Skydive. [Raw data and methodology](docs/demo-and-benchmarks.md) · [GitHub Actions run](https://github.com/plantrungnampl/flydive/actions/runs/51971509721).

Real desktop measurements are pending. [Historical DeskDive measurements](docs/benchmarks.md) are retained as upstream reference only; they are not FlyDive benchmark results.

---

## Documentation and community

- **Guides**: [Architecture](docs/architecture.md) · [Configuration (`v1` &amp; `v0.3` migration)](docs/configuration.md) · [CLI, TUI &amp; ACP](docs/cli-and-tui.md) · [Benchmarks &amp; notes](docs/benchmarks.md) · [macOS](docs/macos.md) · [Wayland &amp; X11](docs/wayland.md)
- **Web &amp; AI index**: [v0.4.0 Architecture Note (7 languages)](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/) · [`llms.txt`](llms.txt) · [`SKILL.md`](skills/flydive/SKILL.md)
- **Community &amp; governance**: [Discussions](https://github.com/plantrungnampl/flydive/discussions) · [CONTRIBUTING.md](CONTRIBUTING.md) · [GOVERNANCE.md](GOVERNANCE.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](ACCESSIBILITY.md) · [SECURITY.md](SECURITY.md) · [Code signing policy](SECURITY.md#code-signing-policy) · [NOTICE](NOTICE) · [`MIT`](LICENSE-MIT) OR [`Apache-2.0`](LICENSE-APACHE)
