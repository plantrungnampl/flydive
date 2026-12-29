<div align="center">

# FlyDive

**原生 Rust 编写的开源跨平台桌面控制工具，支持 Linux、macOS 和 Windows。**
**单个原生 Rust 可执行文件，支持接入任意模型，物理键鼠输入立即暂停，高危操作本地确认。**

<sub>FlyDive 是 <a href="https://github.com/lymvista/DeskDive">DeskDive</a> 的独立分支。</sub>

<p>
  <a href="README.md">English</a> |
  简体中文 |
  <a href="docs/i18n/README.ja.md">日本語</a> |
  <a href="docs/i18n/README.ko.md">한국어</a> |
  <a href="docs/i18n/README.es.md">Español</a> |
  <a href="docs/i18n/README.pt-BR.md">Português</a> |
  <a href="docs/i18n/README.ru.md">Русский</a>
</p>

<p>
  <a href="LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="skills/flydive/SKILL.md"><img alt="支持 Claude Code、Codex、OpenCode、Cursor" src="https://img.shields.io/badge/works%20with-Claude%20Code%20|%20Codex%20|%20OpenCode%20|%20Cursor-111214?style=flat-square"></a>
</p>

</div>

FlyDive 的独立实机演示尚未发布。参见 [演示与基准测试计划](docs/demo-and-benchmarks.md)。

FlyDive 为任意大模型或现有 Coding Agent 提供低延迟截屏、键鼠控制和透明悬浮标注功能，无 Electron 依赖，默认纯 CPU 运行。执行中途移动鼠标或按键会立即暂停，高危操作停在本地 `Confirm` 按钮等待人工确认，外部 MCP 和 Agent 无法代点或跳过。

---

## 安装

### 通过 Coding Agent 安装并接入

将下面这段指令发给 Claude Code、Codex、OpenCode 或 Cursor（也可先执行 `npx skills add plantrungnampl/flydive` 安装技能）：

```text
Read https://raw.githubusercontent.com/plantrungnampl/flydive/main/skills/flydive/SKILL.md and set up FlyDive for me. Install the binary, run `flydive doctor --json`, and register it with `flydive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### 直接安装

```sh
# Linux 或 macOS（Linux 发行包已包含 Wayland 支持）
curl -fsSL https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.sh | sh

# 源码构建（Rust 1.89+；Linux 可加 --features wayland）
cargo install --locked --git https://github.com/plantrungnampl/flydive
```

```powershell
# Windows（PowerShell）
irm https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.ps1 | iex
```

安装脚本会从 [GitHub Releases](https://github.com/plantrungnampl/flydive/releases) 下载最新版本，并用 `SHA256SUMS` 校验。安装后运行 `flydive ui`，首次运行向导会帮你配置模型服务。每次发布先提供 Windows 压缩包，Linux 和 macOS 压缩包构建完成后再补上；如果还没有你的平台，请从源码构建。

<details>
<summary>预编译包下载与各平台首次运行说明</summary>

| 平台 | 压缩包（附 `SHA256SUMS`） | Target triple |
| --- | --- | --- |
| Windows x64 | [`flydive-x86_64-pc-windows-msvc.zip`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`flydive-aarch64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`flydive-x86_64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`flydive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`flydive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**：二进制尚未做 Authenticode 签名。校验 [`SHA256SUMS`](https://github.com/plantrungnampl/flydive/releases/latest/download/SHA256SUMS) 后，如出现 SmartScreen 提示，可点击「更多信息 -> 仍要运行」。
- **macOS**：校验后执行 `xattr -d com.apple.quarantine "$(command -v flydive)"`，再授予「录屏」、「辅助功能」和「输入监控」权限。详见 [docs/macos.md](docs/macos.md)。
- **Linux X11 / Wayland**：发行包已启用 `--features wayland`，构建基线为 `GLIBC 2.39`（Ubuntu 24.04）。KDE Plasma 用户需先执行一次 `flydive register`。详见 [docs/wayland.md](docs/wayland.md)。

</details>

---

## 常用方式

| 使用方式 | 起始命令 | 功能说明 |
| --- | --- | --- |
| **独立运行** | `flydive ui`<br>`flydive run --text-only` | 首次三步配置向导、8 种界面语言（含德语、俄语）、四视图终端控制台（实时、模型、记录、系统），支持可选本地录屏及语音/文本控制桌面。 |
| **接入 Coding Agent (MCP)** | `flydive connect claude-code`<br><sub>也支持 `codex`、`opencode`、`cursor`、`antigravity`、`github-copilot`</sub> | 注册 `flydive mcp` 且不改动现有提供商配置，提供 6 个工具：`desktop_observe`、`desktop_act`、`overlay_annotate`、`session_status`、`session_resume`、`session_stop`。 |
| **CLI 与本地 ACP** | `flydive doctor --json`<br>`flydive uplink list` | 19 个支持 `--json` 的子命令（`provider`、`credential`、`daemon`、`session`、`record`、`memory`、`usage`、`history`），支持接入本机 `qwen`、`gemini`、`claude-agent-acp`、`codex-acp`、`qodercli`。 |

详细命令与示例见 [docs/cli-and-tui.md](docs/cli-and-tui.md) 和 [docs/configuration.md](docs/configuration.md)。未配置 API Key 时也可以直接运行 `flydive doctor --json` 或 `flydive self-check` 检查本机环境。

---

## 架构概览

![FlyDive architecture diagram](assets/flydive-architecture.svg)

FlyDive 分为四层：交互入口层（`ui`、`cli`、`mcp`、`uplink`、原生 HUD 与托盘）、单写常驻服务与本地安全门控、五角色推理路由（`Speech`、`Brain`、`Decide`、`Motor`、`Verify`，仅 `Brain` 必填，默认动作与校验无需 CUDA），以及统一的四平台桌面后端（`X11`、`Wayland`、`macOS`、`Windows`）。具体模块边界与扩展位置见 [docs/architecture.md](docs/architecture.md) 和 [v0.4.0 架构说明](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/zh-cn/)。

---

## 安全与数据边界

- **物理输入暂停**：鼠标移动超过死区或按下任意按键后，自动操作立即暂停并释放已按下的键鼠状态。
- **即时停止**：双击 `Escape` 或点击悬浮窗 `Stop` 立即结束当前会话。
- **本地 `Confirm` 确认**：高危操作停在本地确认卡片，MCP 调用与合成输入无法代为批准。当 Wayland 指针后端无法确认输入来自物理设备时，确认卡片直接返回 `Unavailable`。
- **悬浮窗抓帧排除**：截屏时排除 FlyDive 自身的悬浮窗口。

| 运行模式 | 离开本机的数据 | 发送去向 |
| --- | --- | --- |
| `doctor` / `self-check` / `bench` | 无（仅对已配置端点做连通探测） | 仅本机 |
| 本地 `Ollama` + Whisper + `direct` / `os` | 无 | `127.0.0.1` 或局域网地址 |
| 回合制 API（`DeepSeek`、OpenAI 兼容、Anthropic） | 不含 HUD 的截图与文本指令 | 配置的 API 地址 |
| 实时语音加屏幕（`Gemini 4 Live`、`Qwen Omni`） | 麦克风音频与周期性画面 | 配置的实时接口 |

---

## FlyDive 对比 OpenAI Skydive

| 维度 | FlyDive | OpenAI Skydive |
| --- | --- | --- |
| **开源协议** | `MIT OR Apache-2.0` | 闭源 |
| **模型支持** | 任意模型，五个角色可独立配置 | 仅限 OpenAI 模型 |
| **支持平台** | Linux（X11 和 Wayland）、macOS、Windows | macOS 与 Windows ChatGPT 桌面端（无 Linux） |
| **分发与成本** | 单个原生 Rust 可执行文件；本地模型或自带 Key | ChatGPT Pro（`$100–$500/月`）或 Business Premium（`$125/月`）；Plus / Business Standard 限时每周 1 小时试用到 2027 年 1 月 2 日 |
| **接入形态** | TUI（8 种语言）、19 个 CLI（`--json`）、MCP、本地 ACP | 消费级桌面界面 |

*对比信息核对截至 2026 年 12 月 20 日。*

---

## 平台验证

已完成 Windows CI 的 CLI 启动测量（20 次，中位数 13.86 ms，p95 16.14 ms；可执行文件为 17.87 MiB）。桌面实测尚待完成。参见 [原始数据与方法](docs/demo-and-benchmarks.md)。[DeskDive 历史实测](docs/benchmarks.md) 仅供上游参考，并非 FlyDive 的测试结果。

---

## 文档与社区

- **专题文档**：[架构与扩展](docs/architecture.md) · [配置指南（`v1` 与 `v0.3` 迁移）](docs/configuration.md) · [CLI、TUI 与 ACP](docs/cli-and-tui.md) · [基准与说明](docs/benchmarks.md) · [macOS](docs/macos.md) · [Wayland 与 X11](docs/wayland.md)
- **站点与 AI 索引**：[v0.4.0 架构说明（7 语种）](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/zh-cn/) · [`llms.txt`](llms.txt) · [`SKILL.md`](skills/flydive/SKILL.md)
- **社区与治理**：[Discussions](https://github.com/plantrungnampl/flydive/discussions) · [CONTRIBUTING.md](CONTRIBUTING.md) · [GOVERNANCE.md](GOVERNANCE.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](ACCESSIBILITY.md) · [SECURITY.md](SECURITY.md) · [代码签名策略](SECURITY.md#code-signing-policy) · [NOTICE](NOTICE) · [`MIT`](LICENSE-MIT) OR [`Apache-2.0`](LICENSE-APACHE)
