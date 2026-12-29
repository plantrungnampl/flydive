# Configuration Guide (`flydive.toml` v1)

FlyDive stores configuration in `~/.config/flydive/flydive.toml` (or pass `--config <FILE>` on any command). Secrets never belong in `flydive.toml`.

See the annotated template in [`flydive.example.toml`](../flydive.example.toml).

## Why five roles (and why you only need one model)

FlyDive separates desktop automation into five independent roles under `[routing]`:

| Role | What it does | Built-in default (no model needed) |
| --- | --- | --- |
| `speech` | Turns voice into text or forwards realtime audio | `"disabled"` (or `"passthrough"` for realtime voice and screen models) |
| `brain` | Reads the goal and screenshot, plans the next step | **Required for standalone `flydive run`** |
| `decide` | Fast yes/no/choice guardrails (addressability, risk checks) | `"local"` (built-in deterministic rules) |
| `motor` | Translates a target into pointer coordinates | `"direct"` (direct coordinates, zero CUDA) |
| `verify` | Checks whether an action changed the expected screen/window state | `"os"` (instant OS predicate checks, zero CUDA) |

You can reuse one provider across multiple roles and override `model` per role:

```toml
version = 1

[providers.shared]
kind = "deepseek-chat"
endpoint = "https://api.deepseek.com"
api_key_env = "DEEPSEEK_API_KEY"
credential_name = "work"
thinking = false

[routing]
speech = "disabled"
brain = { provider = "shared", model = "deepseek-chat" }
decide = "local"
motor = "direct"
verify = { provider = "shared", model = "deepseek-reasoner" }

[control]
model_timeout_secs = 60
action_block_enabled = false

[ui]
locale = "en"
hud_scale = 1.0
```

## Explicit model IDs (no hidden stale defaults)

Generic and local provider kinds do **not** silently inject hardcoded legacy model IDs. Set `model = "<your-model-id>"` explicitly (on `[providers.<name>]` or per role inside `[routing]`) for:

- `openai`, `openai-compat`, `openai-compatible`, `openai-responses`
- `anthropic`
- `gemini-http`
- `ollama`
- `openai-transcribe`
- `cerebras`
- `sglang-omni`, `openai-grounding`

If `model` is omitted on these kinds, FlyDive returns a configuration error. Official single-protocol endpoints keep aligned defaults: `deepseek-chat` -> `deepseek-chat`, `gemini-live` -> `gemini-4-live`, and `qwen-omni-realtime` -> `qwen3.8-omni-flash-realtime`.

## Storing API keys privately

Use environment variables (`DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `DASHSCOPE_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`) or FlyDive's owner-only credentials store (`~/.config/flydive/env`, `chmod 600`):

```sh
# Preferred: reads one secret from stdin (never appears in process argv)
printf '%s\n' "$DEEPSEEK_API_KEY" | flydive credential set work

# Inspect stored key names (values are never printed)
flydive credential list
```

Local loopback endpoints (`127.0.0.1`, `localhost`) skip API keys unless you explicitly set `api_key_env` or `credential_name`.

## Execution modes, pacing, Hold, and HUD settings

Under `[control]`:
- `execution_mode`:
  - `"standard"` (default) runs routine actions directly and pauses risky actions at the local `Confirm` card. Risky means: sending or posting something, deleting, discarding or overwriting, paying or buying, closing tabs or windows that FlyDive did not open, ending the Windows session, running a command, installing software and changing a switch in Windows Settings. Opening apps, Settings pages and plain web addresses, ordinary clicks and typing are routine. An address with risky words such as `delete` or `pay` still asks, unless they are only what it searches for. Typed words do not ask, whatever they say, because they do nothing until Enter follows. Enter, and text with line breaks, ask where they could send or run something. Discarding a draft or changes asks too. On Windows, so does accepting a dialog that says it deletes or discards something, with its Yes or OK button, Space or a letter. No and Cancel do not ask. Where Enter asks on Windows: see [Windows](windows.md#when-enter-asks).
  - `"step_confirm"` requires local confirmation before each desktop action and each still export.
  - `"dry_run"` plans and reports actions without touching the desktop (`executed = false`).
  - `"guide"` draws annotations and guidance with zero desktop input execution.
- `pacing`:
  - `"quick"`: minimal pause before clicking.
  - `"standard"` (default): balanced human-readable motion.
  - `"calm"`: adds a `300 ms` pre-click guard; user pointer movement past the guard threshold (`3 px` observed on 2x macOS) cancels the click cleanly.
- `max_hold_ms`: default `250`, allowed range `1` to `1000`. Bounds any `Bounded Hold` gesture before unconditional release.
- `auto_resume_secs`: `0` (off) by default, allowed range `0` to `60`. When set, a command you interrupt by using the mouse or keyboard starts again once both have been quiet for this many seconds. FlyDive takes a fresh screenshot and asks the Brain to continue from the current screen; no coordinates or approvals carry over. `Esc` cancels the wait and drops the command. Pausing also ends the wait, but **Resume** can still continue the command. FlyDive also waits for you after ten restarts in a row that carried out no action, when a confirmation card was open, after any step you approved on a card, in `"guide"` mode, and for commands sent by the CLI or an external client. A Windows administrator prompt is handled separately, see [Windows](windows.md#administrator-prompts-and-windows).
- `max_task_minutes`: `60` by default, allowed range `1` to `1440`. The longest one command may work before FlyDive pauses. Longer runs cost more model tokens. **Resume** continues the command with a fresh limit. Time that a Confirm card waits for you does not count. FlyDive versions before this setting refuse a file that contains it.
- `model_timeout_secs`: `60` by default. How long the Brain may go on without any change on screen, not how long the whole command may take. A `timeout_secs` on the Brain's provider replaces it. An action, a look or a wait that finds the screen changed starts it again, and the time FlyDive waits because the model asked for it does not count.
- `pointer`: `"system"` (default) or `"virtual"`. Windows only. The default was `"virtual"` in earlier builds.
  - `"virtual"` gives FlyDive a pointer of its own, drawn as a dark arrow. Your mouse pointer stays where it is, and moving it does not pause FlyDive. Clicking, scrolling, typing, or moving the mouse while FlyDive holds a button still does. See [windows.md](windows.md#pointer-of-its-own) for the programs that need the real pointer.
  - `"system"` moves your mouse pointer, so it also works in programs that ignore mouse messages. While a command runs you cannot use the mouse for something else: moving it pauses FlyDive.
- `unknown_text_focus`: `"block"` (default) or `"confirm"`. On macOS, `"confirm"` allows a named single-operation approval prompt only when both accessibility queries return `kAXErrorNoValue` (`-25212`) for the same stable foreground application and window. Secure input, secure fields, and query errors always block.
- `interrupt_on_external_input`: `false` by default. When enabled, external injected input may pause or trigger double-Escape, never approve confirmations, send F8 pointing, or restore monitor health.
- `conversational_pointing`: opt-in Hold-F8 pointing cue (disabled unless configured).
- `wayland_monitor`: `false` by default. Enables opt-in read-only evdev monitoring for physical interruption tracking on Linux Wayland.
- `wayland_restore_token`: `false` by default. Permits storing only the ScreenCast selection token privately so repeated Wayland captures can reuse the chosen screen. Grants no input or approval rights.

### Voice capture timing and wake words

Under `[control]`, optional voice settings govern local speech segmentation and wake-word gating:

- `wake_enabled`: `false` by default. When `true`, spoken commands must start with one of `wake_words` before being forwarded to the Brain, and raw audio passthrough to audio-capable Brains is disabled.
- `wake_words`: `[]` by default. Required and must be non-empty when `wake_enabled = true`; entries cannot be blank or contain literal credentials.
- `early_asr_ms`: `250` by default (milliseconds; must be `<= min_silence_ms`). Pause threshold at which a controlled HTTP transcriber (`openai-transcribe`) may send an early preview before the utterance commits.
- `min_silence_ms`: `600` by default (milliseconds; must be `>= early_asr_ms`). Trailing silence required to commit an utterance on a controlled HTTP transcriber. When `[control.speech_eot]` predicts an incomplete turn, the silence window can extend up to `2 * min_silence_ms`.
- `min_speech_ms`: `100` by default (milliseconds; must be `>= 1`). Minimum voiced duration required before starting an utterance, filtering brief isolated noise bursts.

**Wake-word matching rules:**
- Matching checks the start of the transcript after trimming leading whitespace, case-insensitively for ASCII wake words.
- ASCII wake words require a boundary after the word (end of text, whitespace, or `,`, `:`, `，`, `：`, `!`, `！`) so `"Dive"` does not match `"Diver"`. Non-ASCII wake words match as a direct prefix without requiring a space.
- If multiple entries match, the longest wake word wins and the matched prefix plus trailing separators are stripped before execution. Spoken `stop` / `cancel` cues during an active or reviewing turn still work with or without a wake word.

**Local transcription requirement:**
- When `wake_enabled = true`, FlyDive refuses to stream raw microphone PCM to remote speech endpoints (`"Wake words require local transcription"`). Pair `wake_enabled = true` with a loopback HTTP transcriber (`127.0.0.1`, `::1`, or `localhost`, such as `whisper.cpp`, `faster-whisper`, or `LocalAI` using `kind = "openai-transcribe"`).
- If `[control.speech_eot]` is also configured with `wake_enabled = true`, its `endpoint` must likewise resolve to a loopback host (`127.0.0.1`, `::1`, or `localhost`).

Under `[ui]`:
- `locale`: `"en"`, `"zh-cn"`, `"ja"`, `"ko"`, `"es"`, `"pt-br"`, `"ru"`, `"de"`
- `hud_style`: `"pill"`, `"companion"`, `"tray-only"`
- `hud_anchor`: `"top-left"`, `"top-right"`, `"middle-left"`, `"middle-right"`, `"bottom-left"`, `"bottom-right"`
- `hud_scale`: `0.5` to `3.0`
- `hud_monitor`: optional display identifier pinning HUD placement independently of the captured display. Can be overridden per invocation with `--hud-monitor <ID>`.
- `share_annotations`: `false` by default. On Windows, allows only the separate non-interactive passive annotation layer to be shared when display affinity exclusion is effective. Pill, Panel, Canvas, Confirm, review previews, the answer label, the command box, and REC remain excluded.

The answer label shows the first 600 characters of the last answer. It stays until you press its × button, type `clear`, get a newer answer, or quit FlyDive. It hides only while a Confirm card is open. On Windows and macOS you can select its text, press Ctrl+C (Cmd+C on macOS), or use its copy button to copy the whole answer (up to 20,000 characters). On Linux the label has no buttons, so type `clear` to close it. While a command runs, clicks pass through it. FlyDive places it beside the text field or spot that the answer is about. Without such a spot, it uses the emptiest place on that display, clear of the bar, the command box, and the taskbar. The label is not part of a recorded HUD.

On Windows the command box is a native text field, so selection, Ctrl+A/C/X/V/Z, word movement, and input methods work as in other programs. It keeps an unsent draft when it closes, and empties only when the command starts. The draft stays in memory: it is not logged, saved, or sent before you submit it.

Closing the command box, for example by clicking outside it, returns FlyDive to ready when no command was running. If opening the box interrupted a command or a Confirm card, FlyDive pauses instead and waits for Resume.

Approve a Confirm card with its button. On Windows, Enter works too once the card has been on screen for 0.7 seconds and you have not just typed something else. Esc cancels. A card for a command that you typed or spoke waits for you, up to `max_task_minutes`, and shows a countdown in its last minute. If nobody answers, the step is not carried out and FlyDive pauses. Cards for the CLI and for external clients close after 10 seconds. After you approve, you can move the mouse: FlyDive waits until it rests, then looks at the screen again. If you keep moving it for 3 seconds, FlyDive pauses. If the screen changed in the meantime, nothing is carried out. FlyDive shows a new card for the same step, at most twice in a row, or asks the model to look again.

When three actions in a row change nothing on screen, or cannot be confirmed, FlyDive tells the model so and lets it try another way. If that happens a third time without any action working in between, FlyDive pauses. For realtime Brains, action blocks and external clients it pauses the first time.

For a longer request, a Brain that is not realtime can keep a task list with notes. FlyDive shows it to the model again with every screenshot, together with your request, also after Resume. When a conversation gets very long, FlyDive leaves out its oldest steps, never your request. The list stays in memory only and is dropped when the command ends.

When the connection to a Brain that is not realtime breaks in the middle of a command, or its server answers 502, 503 or 504, FlyDive asks again up to four times, after 1, 2, 4 and 8 seconds. It carries out only complete answers, so asking again does not repeat an action. A failure on the first step of a command, or after the model has started to write its answer, is reported at once.

**Resume** continues a command that you typed or spoke when your mouse or keyboard, the Pause button or the command box interrupted it, also while a card was open or after a step you approved. It also continues one that FlyDive stopped by itself, because its actions kept changing nothing on screen, it reached a time limit, or nobody answered a card. A new command after such a pause is told about the interrupted one, so "go on" works too. The HUD says so while it is paused. FlyDive takes a fresh screenshot and tells the model which kinds of action were already carried out and which were cut off with an unknown outcome. No coordinates, cards or approvals carry over, and an action that you approved before always needs a new card. `Esc`, Cancel, Stop and a session reset drop the command, and so does another error. After a new command, Resume continues the new one. Commands from the CLI and from external clients never start again. The interrupted command stays in memory only.

CLI HUD overrides (per invocation):
- `--hud auto`: falls back gracefully without failing when no overlay surface is available (disclosed in host status).
- `--hud-monitor <ID>`: overrides `[ui] hud_monitor` for the invocation.
- `--locale`, `--hud-style`, `--hud-anchor`, `--hud-scale`, `--hud-top-offset`, `--skin`.

## Privacy, Policy, Surface, Frame Tap, Events, Companion, and Voice Output

All new `v0.5.0` extension sections are strictly optional and default-off / fail-closed where applicable. Unknown keys inside these tables are rejected (`deny_unknown_fields`).

```toml
[privacy]
# App identifiers excluded before semantic reads, observation crops, and frame sharing.
excluded_apps = []

[policy]
require_verified_non_protected_entry = false
allowed_apps = []
allowed_url_hosts = []

# Optional supervised external evaluator returning structured pass/review/deny decisions.
[policy.external]
program = "/path/to/evaluator"
args = []

[surface]
source = "native" # "native" or "external"

# Required only when source = "external". Control and text remain off unless opted in.
[surface.external]
program = "/path/to/surface-adapter"
args = []
allow_control = false
allow_text = false

[frame_tap]
enabled = false
max_fps = 15 # capped at 30

[session_events]
enabled = false

[logging]
level = "warn"
format = "text" # "text" or "jsonl"
max_file_bytes = 2097152 # 0 disables file writes; nonzero range is 4096 to 16777216
# file = "flydive.log" # optional, see daemon.log, run.log and ui.log below

[companion]
enabled = false
allow_prompts = false
voice_gate = false
allow_pointer_hint = false

[voice_output]
enabled = false
# endpoint = "https://..."
# model = "..."
# voice = "..."
# sample_rate = 24000
```

- `[privacy] excluded_apps`: checked before semantic reads and pre-crop observation publication; excluded or unidentifiable apps fail closed when coverage is required.
- `[policy]` and `[policy.external]`: restrict individual proposed effects without blocking key release or cleanup. See [`host-protocol.md`](./host-protocol.md) for `PolicyDecision` and refusal codes.
- `[surface]` / `[surface.external]`: binds either the native desktop or one exclusive external surface adapter (`allow_control = false` and `allow_text = false` by default).
- `[frame_tap]`: default-off local sharing of clean excluded frames only. Automatically revokes when capture exclusion is unverified, a protected field or review is active, or the session pauses/stops.
- `[session_events]`: enables the bounded Schema `1` ring buffer read via `flydive events --jsonl --after <sequence>`. See [`session-events.md`](./session-events.md).
- `[logging]`: configures redacted operational logs across `level` (default `"warn"`, supports per-domain overrides such as `"warn,control=debug"`), `format` (`"text"` or `"jsonl"`), `max_file_bytes` (default `2097152`, `0` disables file writes, nonzero range `4096` to `16777216`), and optional `file`. `flydive run`, the daemon, and `flydive ui` default to `run.log`, `daemon.log`, and `ui.log` in `~/.config/flydive/run`, readable only by your account. The console keeps its own log separate from the configured daemon file. To override the console log path, use `flydive ui --log-file <PATH>`. A full file moves to `.1`, so each log uses at most twice `max_file_bytes`. At the default level the log names every failed action, for example `action=click detail=The target moved, changed or disappeared message=action_failed reason=stale_target step=3`, and every rejected model tool call with the names of its invalid parameters. When FlyDive itself holds input back, an `input_blocked` entry names the cause: `awaiting_observation`, `input_held`, `binding_changed` or `surface_unsupported`. With `"warn,control=info,models=info"` it also separates the two halves of a step: `action_checked` gives the verdict, the observations compared, and the time spent on the new screenshot (`capture_ms`) and on the check (`verify_ms`), while `Post-action screen delivered` says when a live model received the screen (`waited_ms`) and whether it was `unchanged`. `Post-action screen unavailable` is logged at the default level. It never contains typed text, prompts, answers, window titles or parameter values. The same reason codes appear as `failure` in `flydive history`. Read rotated daemon logs with `flydive daemon logs`. Global CLI flags (`--log`, `--log-format`, `--log-file`) override individual fields.
- `[companion]`: gates companion prompts, fail-closed `VoiceGateHint`, and `PointerHint` cues. Physical takeover and F8 always supersede companion hints.
- `[voice_output]`: optional `/v1/audio/speech` PCM synthesis for committed final replies (suppressed when the Brain itself emits audio).

## Provider-level options (`[providers.<name>]`)

- `timeout_secs`: optional positive integer (`>= 1`).
- `vision_max_edge`: optional positive pixel limit (`>= 1`); HTTP Brain defaults to `1280` without upscaling.
- `vision_detail`: optional image detail (`auto`, `low`, `high`, or `original`); Gemini Live maps `low`/`high` to `mediaResolution`.
- `http_headers`: optional map of non-secret public HTTP headers sent on HTTP model and transcription requests only (never on proxy handshakes or WebSocket upgrades).
- `transcription_language`: optional BCP 47 tag sent only on Speech transcription requests, independent of `[ui] locale`.
- `supports_store_false`: opt-in confirmation that a Responses endpoint actually honors `store: false` for client-managed replay (unverified endpoints refuse replay).
- `tools`: explicit toggle for conversational mode (`tools = false` disables tool execution routes).
- `strict_confirmed_playback`: when `true`, fails configuration unless the provider supports confirmed playback timing (`PlaybackPrecision::Confirmed`).
- `[providers.<name>.lifecycle]`: optional capability declarations (`install_snapshot`, `drain`, `frame_delivery`, `pointing`, all `false` by default) for realtime/lifecycle endpoints. See [`realtime.md`](./realtime.md).
- `[providers.<name>.cache]`: optional prompt caching fields (`prompt_cache_key`, `anthropic_breakpoint`, `gemini_prefix`, `cache_prompt`, `id_slot`, `keep_alive`).

Ollama Cloud credentials: only HTTPS requests targeting `ollama.com` resolve the default Ollama Cloud API key; HTTP, localhost, custom endpoints, and lookalike hostnames never receive a default cloud key unless `api_key_env` or `credential_name` is set explicitly.

## Optional local recording, screenshots, watch, and EOT

- `[recording]` (human-initiated only via CLI/TUI/popover; never exposed to AI models or MCP): `output_dir`, `include_hud` (`true` by default), `max_disk_mb` (optional cap; old recordings are never auto-deleted).
- `[screenshots]` (Still Export, off by default): set `dir` to enable one clean frame export per turn via `save_screenshot` in `"standard"` or `"step_confirm"`. Paths and image bytes never enter model feedback or memory.
- `[watch]`: optional passive monitor (`enabled = false`, `interval_ms = 2000`, `allow_remote = false`, optional `max_calls`, `condition`).
- `[control.speech_eot]`: optional external HTTP end-of-turn sidecar (`enabled = false`, optional `endpoint`, `timeout_ms`, `threshold`).

## Network proxies

Model HTTP requests and WebSocket upgrades honor `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` (and lowercase variants) plus `NO_PROXY`, supporting `http://` CONNECT tunnels and `socks5://` / `socks5h://` proxies. Unsupported proxy schemes fail cleanly without leaking credentials. Provider-configured `http_headers` are never attached to proxy handshakes or WebSocket upgrade requests. Connectivity probes used by `doctor` and `provider test` stay direct without auth headers.

## Upgrading from v0.3

Existing `v0.3` configs (`[profiles.*]` + string `[routing]`) continue to load automatically in `v0.5.0`. To convert to `version = 1`:

```sh
# Preview the exact unified diff without modifying anything
flydive config migrate

# Apply the migration after saving a private backup
flydive config migrate --apply
```

Run `flydive config show --json` afterwards to verify the resolved providers and role bindings.
