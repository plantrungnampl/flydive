# Windows Setup, UIA Helper, and Capture Isolation

FlyDive supports Windows 10 and Windows 11 (`x86_64`) with a current-SID-locked Named Pipe IPC endpoint, DPI-aware layered HUD rendering, supervised out-of-process UI Automation (UIA) reads, and native URL launching. Stripped `x86_64-pc-windows-gnu` builds measure `15,110,144 B` (`14.410 MiB`), well below the `21 MiB` (`22,020,096 B`) ceiling.

## Suspended Job Object helper supervision (`src/subprocess/windows.rs`)

External evaluators, external surface adapters, and the out-of-process UIA helper run under a Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:

- Child processes start suspended, are assigned to the Job Object (`CreateJobObjectW` + `SetInformationJobObject` + `AssignProcessToJobObject`) before resuming, and run with a cleared environment allowlist.
- Closing or cancelling the supervisor terminates the entire job (`TerminateJobObject`), reaping both the leader process and any descendants holding stdout/stderr handles so pipe reads never hang.
- When `[policy.external]` is configured, each session starts one harmless `cmd.exe` before it accepts commands. The first child process can take hundreds of milliseconds to start, which would count against the evaluator's unchanged `250 ms` limit. The evaluator itself runs only for real decisions.

## Out-of-process UIA semantic snapshot (`flydive.exe --flydive-uia-helper`)

To isolate COM/MTA stalls and protect sensitive fields, Windows semantic snapshots (`snapshot` and `focused_entry`) run inside a supervised helper invoked with `--flydive-uia-helper`:

- Reads properties via `windows` `0.62.2` `GetCurrentPropertyValueEx` and checks unsupported attributes with `CheckNotSupported` (no manual COM vtable offset arithmetic).
- Separates `Unavailable` (helper/query unsupported or failed) from `Protected` (confirmed password or sensitive field) so privacy protection persists rather than collapsing into generic missing data.
- Enforces `[privacy] excluded_apps` using native process/window identity; untitled windows participate in app-exclusion coverage checks (an empty title alone does not reject the window when identity resolves cleanly).
- Semantic snapshots use a `1.5 s` helper budget on Windows so a real UIA walk can finish: on a two-monitor Windows desktop an 89-node snapshot took `250-300 ms` end to end, longer than the `250 ms` budget used for stateless probes, so every semantic-only `desktop_observe` failed with `semantic_only unavailable`. Other platforms keep the `250 ms` bound.
- The password check before typing (`FocusedEntry`) has up to `3 s` on Windows. Each check starts a process, and on a PC whose virus scanner checks new processes it took `170-1460 ms`. While the focus is moving, the helper asks again for up to `800 ms`: a browser shows no focused field until its accessibility tree is ready. If the field is still not clear, FlyDive does not type, and the log says why in an `entry_unavailable` line.
- On Windows 10 Enterprise LTSC KVM (`19044`), live `FocusedEntry` and `Snapshot` queries against foreground `notepad.exe` returned the exact HWND, app name, PID, process lifetime, `protected: false`, and all 27 Notepad UIA nodes (`69.09 ms` end-to-end `FocusedEntry`, `72.53 ms` end-to-end `Snapshot`, working set `11,501,568 B`, peak working set `12,128,256 B` / `11.57 MiB`).

## Window geometry and exact-HWND focus checks

- **`DWMWA_EXTENDED_FRAME_BOUNDS` separation**: Visible window bounds read via `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` (alongside `DWMWA_CLOAKED`) are exposed as separate visible metadata and never silently shift screenshot capture coordinates.
- **Exact-HWND foreground verification**: Foreground focus checks reconcile the exact window handle before admitting text entry or re-evaluating pending confirmation cards, preventing title-collision ambiguity across windows or multi-monitor setups.

## Pointer of its own

By default FlyDive moves your mouse pointer, which also works in programs that ignore mouse messages, and moving the mouse yourself pauses it. With `[control] pointer = "virtual"`, FlyDive clicks without moving your mouse pointer (`src/desktop/win32/pointer.rs`). The HUD draws its pointer as a dark arrow while a command runs. The arrow never appears in screenshots.

How a click reaches a program depends on the class of the window under it:

- **Most programs** (Chrome, Edge, Firefox, Electron, Win32 and Windows Forms programs, File Explorer's file list, menus) get mouse messages in their queue.
- **WPF, WinUI, UWP and Start** ignore such messages. A single left click on a button, link, menu item, check box, radio button, tab, combo box or list item goes through UI Automation in the supervised helper instead.
- **Everything else borrows your pointer** for one press and puts it back about `80 ms` later: other clicks and scrolling in the programs of the second group, every click on the taskbar, drags outside browsers, Electron and plain text fields, title bar drags, scroll bars, disabled windows, and Unity, Unreal and SDL games. If you move the mouse meanwhile, it stays where you moved it.

Limits:

- A program that ignores mouse messages and is not in the lists above does not react to a click. Use `pointer = "system"` (the default) for it.
- A drag along a curve (`via`) goes the same way as any other drag: by message to browsers, Electron and plain text fields, and with your pointer everywhere else.
- Hovering does not last. A page or menu that opens on hover can close again at once.
- Dragging an element that a page marks as `draggable`, or out of a browser window into another program, does nothing. Drawing, selecting text and sliders work.
- The keyboard and the active window are still shared with you.

## Marks on the screen

When you ask FlyDive to find or show something, it draws a box around it with a short label and answers in words as well. Clicks go through the mark. It stays after the answer, and FlyDive removes it when you give the next command, click or scroll in an app, or when the window under it moves, closes or is minimized. A mark can stay over another window that covers the first one.

The model says roughly where the item is and what text it shows. FlyDive then asks UI Automation for the nearest item with that text in the front window and draws the box around it. Without such a text, it uses the item under the box if the two mostly overlap. Otherwise the box stays where the model put it. For each shape, the log line `mark_drawn` has the place the model asked for, the place FlyDive drew, and which of these rules applied. It never has the text.

## When Enter asks

This section is about the Enter that FlyDive presses. Your own Enter approves a Confirm card, except when neither mouse nor keyboard was touched for a minute: the first Enter then does nothing, so that a card you have not seen yet is not approved by accident. The app behind does not get it either. Press Enter again, or click the button.

In a chat, a form or a terminal, Enter sends or runs something, so FlyDive shows a Confirm card first. In standard mode, FlyDive asks UI Automation what has the keyboard focus and presses Enter without a card in these places:

- An address bar or a search box. A search box counts when its name or its role says so. The search of the Start menu asks when the text in it looks like a command.
- The text of a document in Notepad, Notepad++ or Word, and a cell in Excel.
- A button, link, menu item or list item whose name says nothing risky, and that is not in a dialog. A program file, a script and a switch in Windows Settings ask.
- A web page itself or a plain area of it, such as a drawing board, in Chrome, Edge or an app built on the same engine. No dialog may be open on it. A side panel that calls itself a dialog does not count when it is part of the focused area and leaves its middle free.

A second look 0.2 seconds later has to give the same answer. An open dialog or menu that can delete or discard something always asks.

In the Run box, the command decides, however it is confirmed: Enter, Space or a click on OK. A page of Windows Settings (`ms-settings:`), and a short list of Windows tools without anything after their name, such as `winver`, run without a card. Everything else asks: `cmd`, scripts, paths, unknown programs, Ctrl+Shift+Enter, and a command that FlyDive cannot read. Text with a line break always asks there. The card shows what would run. If the command changes after that, FlyDive does not run it. Typing in the box does not ask.

Anything else asks: other text fields, Enter with Ctrl, Shift or Alt, and a control that gives no clear answer. Text with line breaks does not ask in a document or a cell. In a search box it does not ask when its only break is at the end and it does not look like a command. Everywhere else it asks. Delete and Backspace do not ask in a text field or a document, where they only take away text. On cells they ask. Space asks when the control that it presses has a risky name or is a switch in Windows Settings. With `--log warn,control=info`, the log says why Enter asked: `field`, `control`, `dialog`, `unknown` or `lookup_failed`. FlyDive knows only what the app tells accessibility tools. A page that sends something on Enter with nothing in focus and an unmarked dialog looks harmless to it, and so does a field that wrongly calls itself a search box. `execution_mode = "step_confirm"` asks before every step.

## Administrator prompts and windows

Windows shows an administrator prompt (UAC) on a separate secure desktop. No normal program can see it or type in it, so you always answer it yourself. FlyDive never reads, asks for or stores the password.

- When no window is active, FlyDive cannot check where a click or a key would land and refuses it with `preflight_unavailable`. `launch_app` and `open_url` still run, because they land in no window and bring one up. They are refused too while a Windows prompt or the lock screen is showing.
- While a local command runs, FlyDive checks every `250 ms` whether the input desktop is still its own, and whether the foreground program is a Windows prompt (`consent.exe`, `CredentialUIBroker.exe` or `LogonUI.exe`). The lock screen and a password-protected screen saver count as well.
- When a prompt opens, the command waits with the pause cause `system_prompt`. It continues once the prompt has been closed, and the mouse and keyboard quiet, for two seconds, or for `auto_resume_secs` if that is longer. This works even when `auto_resume_secs` is `0`, and it also applies after a step you approved on a card. The new turn starts from a fresh screenshot. A step that needs confirmation gets a new card.
- FlyDive tells the model that a prompt you declined must not be opened again. A command continues by itself after at most three prompts in a row with no action between them. After a fourth, or a prompt that stays open for more than five minutes, only **Resume** continues the command. `Esc` drops it. A command from the CLI or an external client is not repeated.
- A program that runs as administrator accepts no input from a program with fewer rights, and `SendInput` does not report that. Before a click, scroll, drag, key, text or hold, FlyDive posts a message to the target window, and to the window where a drag ends, that no program reacts to. If Windows refuses it, the step ends with `elevated_window`, nothing is sent, and the model is told to leave that step to you.

## Capture exclusion and Hide fallback

- When Windows display affinity (`SetWindowDisplayAffinity` / `GetWindowDisplayAffinity`) is effective, optional `[ui] share_annotations = true` allows sharing only the separate non-interactive passive annotation layer. Pill, Panel, Canvas, Confirm, review previews, and `REC` remain strictly excluded.
- When `GetWindowDisplayAffinity` returns `0` (for example on virtual basic display adapters such as `Microsoft Basic Display Adapter` inside offline VMs), FlyDive refuses passive-layer sharing and falls back to hiding every HUD layer during capture.

## Native `open_url` (`ShellExecuteExW`)

`open_url` invokes `ShellExecuteExW` directly (`src/desktop/win32/launcher.rs`) instead of spawning a shell script, allowing clean launch and foreground activation of the registered default handler without shell quoting hazards. FlyDive then waits up to 1.5 seconds for the browser to come to the front before it takes the next screenshot. After Enter or a shortcut with the Windows key, it waits up to 0.6 seconds for another window to come to the front. When a screenshot after a step shows no window in front, it takes up to three more, 0.1 seconds apart.

## UTF-8 BOM preservation in `flydive connect`

Windows PowerShell and editors frequently write JSON config files starting with a UTF-8 BOM (`EF BB BF`). `flydive connect` normalizes the BOM when parsing, updates only the FlyDive entry atomically, and restores the original BOM bytes on write.

## Native Win32 ACL private storage (`src/private_fs/windows.rs`)

FlyDive enforces private file and directory permissions directly through Win32 security descriptor APIs without spawning PowerShell:

- New directories use a protected `OICI` user-only DACL (`O:{user}D:P(A;OICI;GA;;;{user})`), while new files use a protected non-inheritable user-only DACL (`O:{user}D:P(A;;GA;;;{user})`).
- The daemon named pipe uses the same current-user-only DACL without granting `ALL APPLICATION PACKAGES`, so sandboxed AppContainer clients receive Win32 error `5` (`ERROR_ACCESS_DENIED`). CLI commands report transport `PermissionDenied` as `permission_denied` with exit code `5` (`blocked`) rather than `unavailable` (`4`); run `flydive mcp` and daemon CLI commands in the regular Medium-integrity user session outside AppContainer sandboxes.
- Credential files remain strict (`TokenUser`-only protected DACL, single link, no reparse point).
- Existing logs, telemetry ledgers, and memory files created by earlier releases with inherited DACLs upgrade cleanly in place on opt-in open, including populated legacy directories (preserving child access via `OICI` propagation) and elevated Administrator tokens whose default object owner is `TokenOwner` (migrated to `TokenUser` only after checking identity, link count, reparse status, and absence of explicit non-user allow ACEs). Already `TokenUser`-owned files and directories upgrade without requesting `WRITE_OWNER`.

## Annotation accessibility boundaries

Passive overlay annotations are visual-only by default. See [`ACCESSIBILITY.md`](../ACCESSIBILITY.md) for current screen-reader limits on Windows. Live MSAA live-region delivery probing confirmed event delivery without stealing window activation (`73.26 ms` Russian, `101.89 ms` English), while end-to-end NVDA speech output remains untested in offline automation.

## Verified Windows 10 KVM baseline (`v0.5.0`) and gated items

Tested on offline Windows 10 Enterprise LTSC (`19044`, `1920x1080`, `144.0 DPI` / `1.50x`, `EnableLUA=0`):
- `doctor --json`: `6/6 ok: true` (physical input monitoring, input injection, DPI scaling, Hide fallback capture exclusion, Media Foundation H.264 recording).
- `native_win32_suite.exe`: `61/0/15` default plus `8/8` live Session 1 `--ignored` tests (including MSAA live-region delivery probe, sub-120 wheel deltas, `1,000` interleaved `SendInput` reports in `309.53 ms`, file reparse-point refusal, suspended Job Object reaping, untitled-window exclusion coverage, exact-HWND + DWM visible bounds, ineffective-WDA Hide fallback), plus `private_fs::` lib suite `8/0/0` verifying populated legacy directory `OICI` propagation, elevated `TokenOwner` migration, and `WRITE_OWNER`-free upgrades on NTFS.
- Physical escape & hardware topology: real QMP HID Escape relinquishment `t2 - t0 = 2.57 ms <= 100 ms`; `xhci-hotplug` (`MICE 2 -> unplug qahid.0 -> MICE 1 -> plug -> MICE 2`) kept daemon PID `4388` and nonce `ready`; `no-mouse` boot passed `doctor 6/6` and daemon `ready`.
- Stress & visual: `10/10` start/stop cycles (working set `47,149,056 -> 47,194,112 B`), `5/5` forced-kill (`taskkill /F`) named-pipe recoveries (`0` stuck keys pre-cleanup), and crisp `1.50x` DPI Pill and console TUI captures.
- Gated items: positive GPU-backed `WDA_EXCLUDEFROMCAPTURE` readback, multi-display excluded-foreground verification, live default-browser `ShellExecuteExW` launch (offline image lacks an HTTP handler), end-to-end NVDA speech output, Windows-host-built UIA helper integration test binaries (cross-compiled test exe embeds the Linux host `CARGO_BIN_EXE_flydive` path), and CI unpacked release archive sizing (`x86_64-pc-windows-msvc`).
