<div align="center">

# FlyDive

**Linux・macOS・Windows 向けのネイティブ Rust 製オープンソース・デスクトップ操作基盤。**
**任意のモデル。単一のネイティブバイナリ。物理入力による即時中断とローカル確認。**

<sub>FlyDive は <a href="https://github.com/lymvista/DeskDive">DeskDive</a> から独立したフォークです。</sub>

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  日本語 |
  <a href="README.ko.md">한국어</a> |
  <a href="README.es.md">Español</a> |
  <a href="README.pt-BR.md">Português</a> |
  <a href="README.ru.md">Русский</a>
</p>

<p>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/flydive/SKILL.md"><img alt="Works with Claude Code, Codex, OpenCode, Cursor" src="https://img.shields.io/badge/works%20with-Claude%20Code%20|%20Codex%20|%20OpenCode%20|%20Cursor-111214?style=flat-square"></a>
</p>

</div>

FlyDive 独自の実機デモは準備中です。[デモとベンチマーク計画](../demo-and-benchmarks.md) を参照してください。

FlyDive は、任意の AI モデル（または普段使いの Coding Agent）に、Electron や CUDA を必要としない高速なローカル画面取得・ポインタ／キーボード操作・クリックスルー HUD を提供します。マウスを動かすかキーを押せば即座に一時停止し、危険なクリックは外部ツールから回避できないローカルの `Confirm` ボタンで止めます。

---

## インストール

### Coding Agent から導入・接続する

Claude Code、Codex、OpenCode、Cursor に以下を貼り付けてください（`npx skills add plantrungnampl/flydive` でも導入できます）。

```text
Read https://raw.githubusercontent.com/plantrungnampl/flydive/main/skills/flydive/SKILL.md and set up FlyDive for me. Install the binary, run `flydive doctor --json`, and register it with `flydive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### 直接インストール

```sh
# Linux / macOS（Linux 版は Wayland 機能を同梱）
curl -fsSL https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.sh | sh

# ソースビルド（Rust 1.89+、Linux では --features wayland を指定可能）
cargo install --locked --git https://github.com/plantrungnampl/flydive
```

```powershell
# Windows（PowerShell）
irm https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.ps1 | iex
```

スクリプトは [GitHub Releases](https://github.com/plantrungnampl/flydive/releases) から最新版をダウンロードし、`SHA256SUMS` で検証します。インストール後に `flydive ui` を実行すると、初回ウィザードでモデルプロバイダーを設定できます。各リリースは Windows 版から公開され、Linux 版と macOS 版はビルドが終わり次第追加されます。お使いの環境のものがまだない場合は、ソースからビルドしてください。

<details>
<summary>バイナリ直リンクと各プラットフォームの初回設定</summary>

| プラットフォーム | アーカイブ（`SHA256SUMS` 同梱） | Target triple |
| --- | --- | --- |
| Windows x64 | [`flydive-x86_64-pc-windows-msvc.zip`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`flydive-aarch64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`flydive-x86_64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`flydive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`flydive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Authenticode 署名前のため、[`SHA256SUMS`](https://github.com/plantrungnampl/flydive/releases/latest/download/SHA256SUMS) を確認のうえ SmartScreen が表示された場合は「詳細情報 -> 実行」を選択してください。
- **macOS**: 検証後に `xattr -d com.apple.quarantine "$(command -v flydive)"` を実行し、画面収録、アクセシビリティ、入力監視を許可してください。詳細は [docs/macos.md](../macos.md)。
- **Linux X11 / Wayland**: `--features wayland` を含み、Ubuntu 24.04（`GLIBC 2.39`）基準です。KDE Plasma は初回に `flydive register` を実行してください。詳細は [docs/wayland.md](../wayland.md)。

</details>

---

## 使い方に合わせた入口

| 用途 | 開始コマンド | できること |
| --- | --- | --- |
| **単体デスクトップアシスタント** | `flydive ui`<br>`flydive run --text-only` | 3 ステップの初回ウィザード、8 言語 UI（ドイツ語・ロシア語対応）、4 画面コンソール（Live / Models / Activity / System）、任意のローカル画面録画に対応。 |
| **Coding Agent への MCP 接続** | `flydive connect claude-code`<br><sub>他: `codex`、`opencode`、`cursor`、`antigravity`、`github-copilot`</sub> | `flydive mcp` の 6 ツール（`desktop_observe`、`desktop_act`、`overlay_annotate`、`session_status`、`session_resume`、`session_stop`）を非破壊で登録。 |
| **スクリプト CLI・ローカル ACP** | `flydive doctor --json`<br>`flydive uplink list` | 19 コマンド（`record` を含む、すべて `--json` 対応）と、`qwen`、`gemini`、`claude-agent-acp`、`codex-acp`、`qodercli` などのローカル ACP 連携。 |

詳細は [docs/cli-and-tui.md](../cli-and-tui.md) と [docs/configuration.md](../configuration.md) を参照してください。

---

## アーキテクチャ概要

![FlyDive architecture diagram](../../assets/flydive-architecture.svg)

FlyDive は、入口層（`ui` / `cli` / `mcp` / `uplink` / ネイティブ HUD）、単一ライター常駐デーモンとローカル安全ゲート、5 ロール推論ルーター（`Speech` / `Brain` / `Decide` / `Motor` / `Verify`、`Brain` のみ必須）、統一された 4 プラットフォームバックエンド（`X11` / `Wayland` / `macOS` / `Windows`）の 4 層で構成されています。詳しくは [docs/architecture.md](../architecture.md) と [v0.4.0 設計ノート](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/ja/)をご覧ください。

---

## 安全性とプライバシー

- **物理操作での即時停止**: マウス移動やキー入力を検知すると即座に一時停止し、押下中の入力を解放します。
- **緊急停止**: `Escape` 2 回押しまたは HUD の `Stop` で即座に停止します。
- **ローカル `Confirm` ゲート**: 危険な操作はローカル確認カードで停止し、MCP や合成入力から承認できません（ハードウェア入力由来を検証できない Wayland バックエンドでは `Unavailable` を返します）。
- **HUD 除外**: 自身のフローティング表示はキャプチャから除外されます。

---

## FlyDive vs OpenAI Skydive

| 項目 | FlyDive | OpenAI Skydive |
| --- | --- | --- |
| **ライセンス** | `MIT OR Apache-2.0` | プロプライエタリ |
| **モデル** | 5 ロール構成で任意モデル | OpenAI モデルのみ |
| **対応 OS** | Linux（X11 / Wayland）・macOS・Windows | macOS / Windows の ChatGPT アプリ（Linux 非対応） |
| **配布・費用** | 単一のネイティブ Rust バイナリ。ローカルモデルまたは独自の API キー | ChatGPT Pro（`$100–$500/月`）または Business Premium（`$125/月`）。Plus / Business Standard は 2027 年 1 月 2 日まで週 1 時間限定 |
| **連携形態** | TUI（8 言語）、19 コマンド CLI（`--json`）、MCP、ローカル ACP | コンシューマ向けデスクトップ UI |

*2026 年 12 月 20 日時点の比較です。*

---

## プラットフォームの検証

Windows CI で CLI の起動を20回測定しました（中央値 13.86 ms、p95 16.14 ms、バイナリ 17.87 MiB）。デスクトップ実測は準備中です。[データと方法](../demo-and-benchmarks.md)。[DeskDive の過去の測定値](../benchmarks.md) は上流の参考資料であり、FlyDive の実測結果ではありません。

---

## ドキュメントとコミュニティ

- **ガイド**: [アーキテクチャ](../architecture.md) · [設定（`v1`・`v0.3` 移行）](../configuration.md) · [CLI・TUI・ACP](../cli-and-tui.md) · [ベンチマークと制限](../benchmarks.md) · [macOS](../macos.md) · [Wayland / X11](../wayland.md)
- **Web・AI インデックス**: [v0.4.0 設計ノート（7 言語）](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/ja/) · [`llms.txt`](../../llms.txt) · [`SKILL.md`](../../skills/flydive/SKILL.md)
- **コミュニティ**: [Discussions](https://github.com/plantrungnampl/flydive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](../../ACCESSIBILITY.md) · [SECURITY.md](../../SECURITY.md) · [コード署名ポリシー](../../SECURITY.md#code-signing-policy) · [NOTICE](../../NOTICE) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
