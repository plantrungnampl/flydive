//! Fixed native launchers only. Never pass model text to a command interpreter
//! or let a child inherit the MCP transport.
use std::process::Stdio;

use tokio::process::Command;
use url::Url;

use super::*;
use crate::desktop::{
    FocusCandidate, FocusMatch, WindowIdentity, WindowInfo,
    focus::{format_ambiguous, pick_focus_window},
};

pub(super) fn focused(observation: &Observation, target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let needle = target.to_lowercase();
    observation.active_window.as_ref().is_some_and(|window| {
        window.id.eq_ignore_ascii_case(target)
            || window.title.trim().to_lowercase() == needle
            || window
                .app
                .as_deref()
                .is_some_and(|app| app.trim().to_lowercase() == needle)
    })
}

/// Validate a direct `focus_window` target (window title, app/class name, or
/// window ID). Subprocess fallback paths still enforce stricter CLI argument
/// checks inside [`launcher`].
pub(super) fn validate_focus_target(target: &str) -> Result<(), ControlError> {
    if target.trim().is_empty() || target.contains(|c: char| c.is_control() && c != '\t') {
        return Err(ControlError::InvalidRequest("Invalid native target".into()));
    }
    Ok(())
}

/// Verify that post-activation focus actually landed on the exact resolved
/// window ID, rejecting wrong windows even when their title matches or
/// contains the requested name.
pub(super) fn verify_focused_window_id(observation: &Observation, expected_id: &str) -> Verdict {
    match &observation.active_window {
        Some(window) if window.id.eq_ignore_ascii_case(expected_id) => Verdict::Confirmed {
            reason: "Window focused".into(),
        },
        Some(window) => Verdict::Contradicted {
            reason: format!(
                "Expected window {expected_id} to be focused, but active window is \"{}\" ({})",
                window.title, window.id
            ),
        },
        None => Verdict::Uncertain {
            reason: format!(
                "Expected window {expected_id} to be focused, but active window was unavailable"
            ),
        },
    }
}

/// ShellExecute can start a process or hand off to an existing one. Pin the
/// first unique process match and never switch windows or repeat the launch.
pub(super) async fn reconcile_foreground(
    work: &mut work::Work,
    target: &str,
    receipt: Receipt,
) -> Result<Evidence, ControlError> {
    use crate::desktop::{FocusMatch, win32_plan};

    work.last = None;
    work.ctx.deadline = work
        .ctx
        .deadline
        .min(receipt.completed_at + Duration::from_secs(5));
    let poll = || async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok::<_, DesktopError>(())
    };
    let id = loop {
        let windows = work
            .wait(work.desktop.list_windows())
            .await?
            .ok_or_else(|| DesktopError::Unavailable("Window enumeration unavailable".into()))?;
        match win32_plan::pick_launch_window(&windows, target)? {
            FocusMatch::Unique(window) => break window.id.clone(),
            FocusMatch::Ambiguous(_) => {
                return Err(DesktopError::Backend("Ambiguous launch window".into()).into());
            }
            FocusMatch::None => work.wait(poll()).await?,
        }
    };

    let mut activated = false;
    let mut completed_at = receipt.completed_at;
    loop {
        let frame = work.capture_raw(work.capture_request.clone(), None).await?;
        // Let the owner process takeover queued during capture or HUD restore
        // before we request activation or publish a foreground claim.
        work.wait(async {
            tokio::task::yield_now().await;
            Ok::<_, DesktopError>(())
        })
        .await?;
        let verdict = verify_focused_window_id(&frame, &id);
        if matches!(verdict, Verdict::Confirmed { .. }) {
            let observation_id = frame.observation_id;
            work.last = Some(frame);
            return Ok(Evidence {
                observation_id,
                verdict,
                elapsed: receipt.started_at.elapsed(),
                completed_at: Some(completed_at),
            });
        }
        if activated {
            work.wait(poll()).await?;
        } else {
            if !work.wait(work.desktop.focus_window_by_id(&id)).await? {
                return Err(
                    DesktopError::Unavailable("Window activation unavailable".into()).into(),
                );
            }
            activated = true;
            completed_at = Instant::now();
        }
    }
}

pub(super) const POLL: Duration = Duration::from_millis(100);

pub(super) async fn pause(work: &work::Work, time: Duration) -> Result<(), ControlError> {
    work.wait(async {
        tokio::time::sleep(time).await;
        Ok::<_, DesktopError>(())
    })
    .await
}

/// Without a complete list, a later window could wrongly pass for a new one.
pub(super) async fn windows_before(work: &work::Work) -> Option<opened::Before> {
    let inputs = work.opened.lock().unwrap().inputs();
    match work.wait(work.desktop.window_identities()).await {
        Ok(Some(windows)) => Some(opened::Before::new(inputs, windows)),
        _ => None,
    }
}

async fn new_windows(work: &work::Work, before: &opened::Before) -> Vec<FocusCandidate> {
    let windows = work.wait(work.desktop.list_windows()).await;
    let mut windows = windows.ok().flatten().unwrap_or_default();
    windows.retain(|w| before.is_new(&w.id));
    windows
}

/// An app that was already running often shows no new window at all.
pub(super) async fn await_new_window(work: &work::Work, before: &opened::Before) {
    let until = Instant::now() + Duration::from_secs(1);
    while new_windows(work, before).await.is_empty()
        && Instant::now() < until
        && pause(work, POLL).await.is_ok()
    {}
}

/// Tell the model what is new, and remember the new window in front as ours.
pub(super) async fn describe_new_windows(
    work: &work::Work,
    before: &opened::Before,
    front: Option<&WindowInfo>,
) -> String {
    let windows = new_windows(work, before).await;
    if let Some(front) = front.filter(|w| before.is_new(&w.id))
        && let Ok(Some(all)) = work.wait(work.desktop.window_identities()).await
        && let Some(window) = all.into_iter().find(|w| w.id == front.id)
    {
        work.opened.lock().unwrap().add(before, window);
    }
    if windows.is_empty() {
        return "No new window was found. If the app is in front, its window may have been open already.".into();
    }
    let listed: Vec<_> = windows
        .iter()
        .take(5)
        .map(|w| {
            let title: String = w.title.chars().take(100).collect();
            let app = w.app.as_deref().unwrap_or("unknown app");
            format!("{title:?} ({app}, id {})", w.id)
        })
        .collect();
    format!("New window: {}.", listed.join(", "))
}

/// Find the one window that `close_window` names.
pub(super) async fn window_to_close(
    work: &work::Work,
    target: &str,
) -> Result<ResolvedStep, ControlError> {
    validate_focus_target(target)?;
    let windows = work.wait(work.desktop.list_windows()).await?;
    let all = work.wait(work.desktop.window_identities()).await?;
    let (Some(windows), Some(all)) = (windows, all) else {
        return Err(DesktopError::Unavailable("close_window works only on Windows".into()).into());
    };
    let chosen = match pick_focus_window(&windows, target) {
        FocusMatch::Unique(window) => window,
        FocusMatch::Ambiguous(matches) => {
            return Err(ControlError::InvalidRequest(format_ambiguous(
                "close_window",
                target,
                &matches,
            )));
        }
        FocusMatch::None => {
            return Err(ControlError::InvalidRequest(format!(
                "close_window failed: no window matches \"{target}\""
            )));
        }
    };
    let window = all
        .into_iter()
        .find(|w| w.id == chosen.id)
        .ok_or_else(|| ControlError::InvalidRequest("That window is no longer open".into()))?;
    Ok(ResolvedStep::CloseWindow {
        window,
        title: chosen.title.clone(),
    })
}

/// A window that hides itself in the tray counts as closed, as with its X.
pub(super) async fn await_closed(work: &work::Work, window: &WindowIdentity) -> Verdict {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(windows)) = work.wait(work.desktop.list_windows()).await
            && !windows.iter().any(|w| w.id == window.id)
        {
            // Let the window behind it draw itself.
            let _ = pause(work, 2 * POLL).await;
            return Verdict::Confirmed {
                reason: "The window closed.".into(),
            };
        }
        if Instant::now() >= until || pause(work, POLL).await.is_err() {
            return Verdict::Uncertain {
                reason: "The window was asked to close and is still open. It may be asking about unsaved work. That answer is the user's.".into(),
            };
        }
    }
}

/// `open` returns before the app shows its window. A screenshot taken at once
/// still has the old window in front, so wait briefly for the change. A page
/// that opens in the window already in front changes nothing here.
pub(super) async fn settle_foreground(
    work: &work::Work,
    before: &Observation,
    limit: Duration,
) -> Result<(), ControlError> {
    let target = work.target(before, None).await?;
    let started = Instant::now();
    let mut changed = false;
    while !changed && started.elapsed() < limit {
        pause(work, POLL).await?;
        changed = work
            .wait(async { Ok::<_, DesktopError>(work.desktop.preflight(&target).await) })
            .await?
            != crate::desktop::CheckResult::Matched;
    }
    if changed {
        // Let the new window finish opening.
        pause(work, 3 * POLL).await?;
    }
    Ok(())
}

pub(super) async fn dispatch(
    work: &work::Work,
    intent: &str,
    target: &str,
) -> Result<DispatchDisposition, ControlError> {
    #[cfg(windows)]
    if intent == "open_url" {
        return work
            .wait(
                work.desktop
                    .open_url(target, work.ctx.cancellation_token.clone()),
            )
            .await;
    }
    work.wait(launch(intent, target)).await?;
    Ok(DispatchDisposition::Dispatched)
}

pub(super) async fn launch(intent: &str, target: &str) -> Result<(), ControlError> {
    #[cfg(target_os = "windows")]
    if intent == "launch_app" {
        return crate::desktop::win32::launch_app(target)
            .await
            .map_err(|err| match err {
                DesktopError::InvalidInput(msg) => ControlError::InvalidRequest(msg),
                other => ControlError::from(other),
            });
    }
    let mut command = launcher(intent, target)?;
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|err| DesktopError::Unavailable(err.to_string()))?;
    if !status.success() {
        return Err(DesktopError::Backend(format!("{intent} failed: {status}")).into());
    }
    Ok(())
}

pub(super) fn validate_target(intent: &str, target: &str) -> Result<(), ControlError> {
    if target.trim().is_empty()
        || target.trim().starts_with('-')
        || target.contains(char::is_control)
    {
        return Err(ControlError::InvalidRequest("Invalid native target".into()));
    }
    if intent == "open_url"
        && !Url::parse(target)
            .is_ok_and(|url| matches!(url.scheme(), "https" | "http") && url.has_host())
    {
        return Err(ControlError::InvalidRequest(
            "Expected an HTTP or HTTPS URL".into(),
        ));
    }
    #[cfg(not(target_os = "windows"))]
    if intent == "launch_app" && target.contains(['/', '\\']) {
        return Err(ControlError::InvalidRequest(
            "Expected an application name".into(),
        ));
    }
    Ok(())
}

fn launcher(intent: &str, target: &str) -> Result<Command, ControlError> {
    validate_target(intent, target)?;
    #[cfg(target_os = "windows")]
    if intent == "launch_app" {
        crate::desktop::win32_plan::app_target(target)
            .map_err(|e| ControlError::InvalidRequest(e.to_string()))?;
        return Err(ControlError::InvalidRequest(
            "Windows launch_app routes directly through desktop::win32::launch_app".into(),
        ));
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let mut command;
    #[cfg(target_os = "linux")]
    {
        command = match intent {
            "open_url" => Command::new("xdg-open"),
            "launch_app" => Command::new("gtk-launch"),
            "focus_window" => {
                let mut focus = Command::new("wmctrl");
                focus.arg("-a");
                focus
            }
            _ => return Err(ControlError::InvalidRequest("Unknown intent".into())),
        };
        command.arg(target);
    }
    #[cfg(target_os = "macos")]
    {
        command = Command::new("open");
        if intent != "open_url" {
            command.arg("-a");
        }
        command.arg(target);
    }
    #[cfg(target_os = "windows")]
    {
        if intent == "focus_window" {
            command = Command::new("powershell.exe");
            command.env_remove("PSModulePath");
            command.env("FLYDIVE_FOCUS", target).args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "if (!(New-Object -ComObject WScript.Shell).AppActivate($env:FLYDIVE_FOCUS)) { exit 1 }",
            ]);
        } else {
            return Err(ControlError::InvalidRequest(
                "Native URL dispatch required".into(),
            ));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err(DesktopError::Unavailable(format!("Unsupported intent: {intent}")).into());
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::WindowInfo;
    use image::RgbaImage;
    use tokio::time::Instant;

    fn observation_with_window(window: Option<WindowInfo>) -> Observation {
        Observation {
            observation_id: 1,
            captured_at: Instant::now(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            },
            frame: Arc::new(RgbaImage::new(64, 48)),
            monitors: Vec::new(),
            active_window: window,
            pointer: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_commands_keep_targets_in_one_argument() {
        for (intent, target, program, args) in [
            (
                "open_url",
                "https://example.org/?a=1&b=2",
                "xdg-open",
                vec!["https://example.org/?a=1&b=2"],
            ),
            (
                "launch_app",
                "org.example.Editor",
                "gtk-launch",
                vec!["org.example.Editor"],
            ),
            (
                "focus_window",
                "Draft & Notes",
                "wmctrl",
                vec!["-a", "Draft & Notes"],
            ),
        ] {
            let command = launcher(intent, target).unwrap();
            assert_eq!(command.as_std().get_program(), program);
            assert_eq!(command.as_std().get_args().collect::<Vec<_>>(), args);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_launcher_is_focus_only() {
        let focus = launcher("focus_window", "Notepad").unwrap();
        assert_eq!(focus.as_std().get_program(), "powershell.exe");
        assert!(launcher("open_url", "https://example.org/?a=b&c=d").is_err());
    }

    #[test]
    fn invalid_targets_are_rejected_before_creating_a_native_command() {
        for (intent, target) in [
            ("open_url", "file:///tmp/document"),
            ("open_url", "text without a scheme"),
            ("launch_app", "/tmp/program"),
            ("launch_app", "-h"),
            ("launch_app", " -h"),
            ("focus_window", "  "),
            ("focus_window", "foo\nbar"),
        ] {
            assert!(matches!(
                launcher(intent, target),
                Err(ControlError::InvalidRequest(_))
            ));
        }
    }

    #[test]
    fn verify_focused_window_id_rejects_wrong_instance_even_with_matching_title() {
        let exact = observation_with_window(Some(WindowInfo {
            id: "0x200".into(),
            title: "Editor".into(),
            app: Some("editor.exe".into()),
            editable: None,
            bounds: None,
        }));
        assert!(matches!(
            verify_focused_window_id(&exact, "0x200"),
            Verdict::Confirmed { .. }
        ));

        let same_title_other_id = observation_with_window(Some(WindowInfo {
            id: "0x100".into(),
            title: "Editor".into(),
            app: Some("editor.exe".into()),
            editable: None,
            bounds: None,
        }));
        assert!(matches!(
            verify_focused_window_id(&same_title_other_id, "0x200"),
            Verdict::Contradicted { .. }
        ));

        let substring_title_other_id = observation_with_window(Some(WindowInfo {
            id: "0x101".into(),
            title: "Editor tips".into(),
            app: Some("chrome.exe".into()),
            editable: None,
            bounds: None,
        }));
        assert!(matches!(
            verify_focused_window_id(&substring_title_other_id, "0x200"),
            Verdict::Contradicted { .. }
        ));

        let missing = observation_with_window(None);
        assert!(matches!(
            verify_focused_window_id(&missing, "0x200"),
            Verdict::Uncertain { .. }
        ));
    }

    #[test]
    fn validate_focus_target_allows_tabbed_titles_while_launcher_stays_strict() {
        assert!(validate_focus_target("Ubuntu   24.04\t[Running]").is_ok());
        assert!(validate_focus_target("- Notes").is_ok());
        for bad in ["  ", "foo\nbar", "foo\rbar", "foo\0bar"] {
            assert!(matches!(
                validate_focus_target(bad),
                Err(ControlError::InvalidRequest(_))
            ));
        }
        assert!(matches!(
            launcher("focus_window", "Ubuntu   24.04\t[Running]"),
            Err(ControlError::InvalidRequest(_))
        ));
    }
}
