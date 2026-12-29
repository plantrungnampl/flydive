//! Win32 visible-window enumeration and exact-HWND activation.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_WINDOW_HANDLE, FILETIME, HWND, LPARAM,
        POINT, RECT,
    },
    Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
    UI::WindowsAndMessaging::{
        EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GetAncestor, GetForegroundWindow, GetPropW,
        GetWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindow, IsWindowVisible, PostMessageW, SW_RESTORE, SetForegroundWindow,
        ShowWindowAsync, WM_CLOSE, WindowFromPoint,
    },
};

use super::{DesktopError, PILL_PROPERTY, PhysicalPixels, rect, win32_plan, window_class};
use crate::control::RefusalCode;
use crate::desktop::{
    AppCoverage, CheckResult, Rect, SurfaceEvidence, TargetBinding, WindowGeometry, WindowIdentity,
    focus::{FocusCandidate, executable_basename},
    viewport::ResolvedPoint,
};

const FOREGROUND_SETTLE_TIMEOUT: Duration = Duration::from_millis(150);
const FOREGROUND_SETTLE_POLL: Duration = Duration::from_millis(10);

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    hr == 0 && cloaked != 0
}

pub(super) fn process_id(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    (thread != 0 && pid != 0).then_some(pid)
}

pub(super) fn process_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 1024];
    let mut len = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || len == 0 {
        return None;
    }
    let full_path = String::from_utf16(&buffer[..len as usize]).ok()?;
    executable_basename(&full_path)
}

fn process_start(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut start = FILETIME::default();
        let ok = GetProcessTimes(
            process,
            &mut start,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        );
        CloseHandle(process);
        (ok != 0).then(|| {
            ((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime)).to_string()
        })
    }
}

/// Capture membership before the screenshot, not after a model has chosen
/// a point. Menus can have no title, no focus and a distinct top-level HWND.
/// Keep only local geometry and identity. Never use the title-filtered list.
pub(in crate::desktop) struct WindowSample {
    foreground: usize,
    visible: Vec<(usize, u32, Rect)>,
}

impl WindowSample {
    pub(super) fn read() -> Option<Self> {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
            if unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 }
                || is_window_cloaked(hwnd)
            {
                return 1;
            }
            if let (Some(pid), Some(bounds)) = (process_id(hwnd), outer_bounds(hwnd)) {
                let sample = unsafe { &mut *(data as *mut WindowSample) };
                sample.visible.push((hwnd as usize, pid, bounds));
            }
            1
        }
        let _pixels = PhysicalPixels::enter().ok()?;
        let mut sample = Self {
            foreground: unsafe { GetForegroundWindow() } as usize,
            visible: Vec::new(),
        };
        // EnumWindows is synchronous. No HWND is retained for dispatch.
        (unsafe { EnumWindows(Some(collect), (&raw mut sample) as LPARAM) } != 0).then_some(sample)
    }

    pub(in crate::desktop) fn stable(&self, current: Option<&WindowIdentity>) -> bool {
        self.foreground == unsafe { GetForegroundWindow() } as usize
            && current.is_none_or(|window| parse_hwnd_id(&window.id) == Some(self.foreground))
    }

    pub(in crate::desktop) fn check(
        &self,
        (x, y): (i32, i32),
        hit: &WindowIdentity,
    ) -> CheckResult {
        let Some(id) = parse_hwnd_id(&hit.id) else {
            return CheckResult::Unavailable;
        };
        if self.visible.iter().any(|(handle, pid, bounds)| {
            *handle == id && hit.process_id == Some(*pid) && bounds.contains(x, y)
        }) {
            CheckResult::Matched
        } else {
            CheckResult::Changed
        }
    }
}

pub(super) fn hit((x, y): (i32, i32)) -> Option<WindowIdentity> {
    let child = unsafe { WindowFromPoint(POINT { x, y }) };
    identity(unsafe { GetAncestor(child, GA_ROOT) })
}

/// Whether this process is the Settings app or the security app of Windows.
pub(crate) fn is_settings(pid: u32) -> bool {
    process_name(pid).is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name.starts_with("systemsettings") || name.starts_with("sechealthui")
    })
}

pub(crate) fn is_excel(pid: u32) -> bool {
    process_name(pid).is_some_and(|name| name.to_ascii_lowercase().starts_with("excel"))
}

/// Whether a button at this pixel is the X of a main window: the last button in
/// the top right corner, whoever draws it. A dialog has an owner and only
/// disappears.
pub(crate) fn close_corner((x, y): (i32, i32)) -> bool {
    const WIDTH: f32 = 48.;
    const HEIGHT: f32 = 40.;
    let root = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    if root.is_null() || !unsafe { GetWindow(root, GW_OWNER) }.is_null() {
        return false;
    }
    let Some(frame) = visible_frame(root) else {
        return false;
    };
    let scale = super::scale_at((x, y));
    let (right, top) = (frame.x.saturating_add_unsigned(frame.width), frame.y);
    (0..=(WIDTH * scale) as i32).contains(&(right - x))
        && (0..=(HEIGHT * scale) as i32).contains(&(y - top))
}

const MENU: &str = "#32768";
/// Also tooltips, lists and other small windows of a XAML app. The Win+X menu
/// is one of these.
const XAML_POPUP: &str = "Xaml_WindowedPopupClass";

/// Visible windows that can be an open menu, and whether Windows has a class for
/// it. A browser draws its menus in ordinary windows in front of its main window.
pub(crate) fn menu_windows() -> Vec<(HWND, bool)> {
    struct Probe {
        foreground: HWND,
        in_front: bool,
        found: Vec<(HWND, bool)>,
    }
    // From the top window down.
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        let probe = unsafe { &mut *(data as *mut Probe) };
        if hwnd == probe.foreground {
            probe.in_front = false;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 || is_window_cloaked(hwnd) {
            return 1;
        }
        let known = matches!(window_class(hwnd).as_deref(), Some(MENU | XAML_POPUP));
        if known || (probe.in_front && process_id(hwnd) == process_id(probe.foreground)) {
            probe.found.push((hwnd, known));
        }
        1
    }
    let mut probe = Probe {
        foreground: unsafe { GetForegroundWindow() },
        in_front: true,
        found: Vec::new(),
    };
    unsafe { EnumWindows(Some(collect), (&raw mut probe) as LPARAM) };
    probe.found
}

pub(crate) fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) != 0 }
}

pub(crate) fn is_classic_menu(hwnd: HWND) -> bool {
    window_class(hwnd).as_deref() == Some(MENU)
}

pub(crate) fn excluded_class(hwnd: HWND, apps: &[String]) -> bool {
    !apps.is_empty()
        && window_class(hwnd)
            .is_some_and(|class| crate::desktop::semantic::app_excluded(apps, || Some(class)))
}

fn identity(hwnd: HWND) -> Option<WindowIdentity> {
    let pid = process_id(hwnd)?;
    Some(WindowIdentity {
        id: format!("{hwnd:p}"),
        app: process_name(pid),
        process_id: Some(pid),
        lifetime: process_start(pid),
    })
}

pub(crate) fn foreground_identity() -> Option<(HWND, WindowIdentity)> {
    let hwnd = unsafe { GetForegroundWindow() };
    Some((hwnd, identity(hwnd)?))
}

pub(super) fn window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    let mut buf = vec![0; len as usize + 1];
    let written = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..written as usize])
}

pub(super) fn outer_bounds(hwnd: HWND) -> Option<Rect> {
    let mut raw = RECT::default();
    (unsafe { GetWindowRect(hwnd, &mut raw) } != 0
        && raw.left <= raw.right
        && raw.top <= raw.bottom)
        .then(|| rect(raw))
}

/// shortcut: another window can cover this one, compare the foreground window
/// too when marks over other apps become a problem.
pub(super) fn window_stayed(window: &crate::desktop::WindowInfo) -> Option<bool> {
    let bounds = window.bounds?;
    let hwnd = parse_hwnd_id(&window.id)? as HWND;
    let _pixels = PhysicalPixels::enter().ok()?;
    Some(unsafe { IsWindowVisible(hwnd) != 0 } && outer_bounds(hwnd) == Some(bounds))
}

fn visible_frame(hwnd: HWND) -> Option<Rect> {
    let mut raw = RECT::default();
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut raw).cast(),
            size_of::<RECT>() as u32,
        )
    };
    (hr == 0 && raw.left < raw.right && raw.top < raw.bottom).then(|| rect(raw))
}

pub(super) fn visible_frame_bounds(id: &str) -> Option<Rect> {
    visible_frame(parse_hwnd_id(id)? as HWND)
}

pub(super) fn app_coverage(source: Rect, apps: &[String]) -> AppCoverage {
    if apps.is_empty() {
        return AppCoverage::Covered;
    }
    let Ok(_pixels) = PhysicalPixels::enter() else {
        return AppCoverage::Uncertain;
    };
    struct Probe<'a> {
        source: Rect,
        apps: &'a [String],
        result: AppCoverage,
    }

    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        // EnumWindows is synchronous. Do not use the title-filtered focus list
        // here: even a nameless tool window can contribute captured pixels.
        let probe = unsafe { &mut *(data as *mut Probe<'_>) };
        if unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 } || is_window_cloaked(hwnd) {
            return 1;
        }
        let coverage =
            win32_plan::window_coverage(probe.source, outer_bounds(hwnd), probe.apps, || {
                if excluded_class(hwnd, probe.apps) {
                    return window_class(hwnd);
                }
                process_id(hwnd).and_then(process_name)
            });
        if coverage != AppCoverage::Covered {
            probe.result = coverage;
        }
        i32::from(coverage != AppCoverage::Excluded)
    }

    let mut probe = Probe {
        source,
        apps,
        result: AppCoverage::Covered,
    };
    let complete = unsafe { EnumWindows(Some(collect), (&raw mut probe) as LPARAM) };
    if complete == 0 && probe.result != AppCoverage::Excluded {
        return AppCoverage::Uncertain;
    }
    probe.result
}

/// Only sample the pinned foreground, its geometry and the intended hit.
/// No title, editable-control, UIA or current-cursor queries at the edge.
pub(super) fn preflight(target: &TargetBinding) -> CheckResult {
    let Ok(_pixels) = PhysicalPixels::enter() else {
        return CheckResult::Unavailable;
    };
    let Some((hwnd, foreground)) = foreground_identity() else {
        tracing::warn!(target: "flydive::control", code = "no_active_window", "target_unavailable");
        return CheckResult::Unavailable;
    };
    let original = &target.evidence;
    // WindowInfo supplies an HWND and app. Compare a PID only if the
    // observation actually pinned one, as a semantic sample can.
    let scoped = |mut live: WindowIdentity, pin: &Option<WindowIdentity>| {
        if pin.as_ref().is_none_or(|w| w.process_id.is_none()) {
            live.process_id = None;
        }
        if pin.as_ref().is_none_or(|w| w.lifetime.is_none()) {
            live.lifetime = None;
        }
        live
    };
    let geometry = outer_bounds(hwnd).map(|outer_bounds| WindowGeometry {
        outer_bounds,
        visible_frame_bounds: visible_frame(hwnd),
    });
    let sampled = target.anchor.map(|anchor| ResolvedPoint {
        anchor,
        region: None,
    });
    let hit = target.anchor.and_then(|(x, y)| {
        let child = unsafe { WindowFromPoint(POINT { x, y }) };
        let root = unsafe { GetAncestor(child, GA_ROOT) };
        let live = if root == hwnd {
            foreground.clone()
        } else {
            identity(root)?
        };
        Some(scoped(live, &original.hit))
    });
    if unsafe { GetForegroundWindow() } != hwnd {
        return CheckResult::Changed;
    }
    let live = SurfaceEvidence {
        foreground: Some(scoped(foreground, &original.foreground)),
        geometry,
        hit,
        ..*original
    };
    let result = target.check(
        crate::surface::SurfaceKind::Native,
        None,
        &live,
        sampled.as_ref(),
    );
    if result == CheckResult::Unavailable {
        // Which part was missing, never which window it was.
        tracing::warn!(target: "flydive::control",
            observation_id = target.observation.observation_id.get(),
            reason = if original.foreground.is_none() { "no_active_window_in_screenshot" } else { "incomplete" },
            bounds_then = original.geometry.is_some(), bounds_now = live.geometry.is_some(),
            hit_then = original.hit.is_some(), hit_now = live.hit.is_some(),
            "target_unavailable");
    }
    result
}

/// Another process owns the frame around the Settings app.
fn frames_settings(frame: HWND) -> bool {
    let class: Vec<u16> = "Windows.UI.Core.CoreWindow\0".encode_utf16().collect();
    let content = unsafe {
        FindWindowExW(
            frame,
            std::ptr::null_mut(),
            class.as_ptr(),
            std::ptr::null(),
        )
    };
    !content.is_null() && process_id(content).is_some_and(is_settings)
}

fn enumerate_visible_windows() -> Result<Vec<FocusCandidate>, DesktopError> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || is_window_cloaked(hwnd) {
                return 1;
            }
            if !GetPropW(hwnd, PILL_PROPERTY).is_null() {
                return 1;
            }
            let title = window_title(hwnd);
            if title.is_empty() {
                return 1;
            }
            let mut app = process_id(hwnd).and_then(process_name);
            let class = window_class(hwnd);
            if class.as_deref() == Some(win32_plan::FRAME_CLASS) && frames_settings(hwnd) {
                app = Some(win32_plan::SETTINGS_EXE.into());
            }
            let out = &mut *(data as *mut Vec<FocusCandidate>);
            out.push(FocusCandidate {
                id: format!("{hwnd:p}"),
                title,
                app,
                class,
            });
        }
        1
    }

    win32_plan::enumerate_windows(|out| unsafe {
        EnumWindows(Some(collect), std::ptr::from_mut(out) as LPARAM)
    })
}

fn parse_hwnd_id(id: &str) -> Option<usize> {
    let trimmed = id.trim();
    let value = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        usize::from_str_radix(hex, 16).ok()?
    } else {
        trimmed.parse::<usize>().ok()?
    };
    (value != 0).then_some(value)
}

fn activate_hwnd(raw: usize, id: &str, cancelled: &AtomicBool) -> Result<bool, DesktopError> {
    let hwnd = raw as HWND;
    if cancelled.load(Ordering::Acquire) {
        return Err(DesktopError::Cancelled);
    }
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Err(DesktopError::Backend(format!(
                "focus_window failed: window {id} is no longer open"
            )));
        }
        if IsIconic(hwnd) != 0 && ShowWindowAsync(hwnd, SW_RESTORE) == 0 {
            return Err(DesktopError::Backend(format!(
                "ShowWindowAsync failed to restore window {id}"
            )));
        }
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(DesktopError::Cancelled);
    }
    // The shell or the restore may have activated the target in the meantime.
    if unsafe { GetForegroundWindow() } == hwnd {
        return Ok(true);
    }
    // Restore or an independent shell activation can still settle after a
    // rejected request. Never retry activation or accept a title match.
    let accepted = unsafe { SetForegroundWindow(hwnd) } != 0;
    let deadline = Instant::now() + FOREGROUND_SETTLE_TIMEOUT;
    let mut foreground = unsafe { GetForegroundWindow() };
    while foreground != hwnd && Instant::now() < deadline {
        if cancelled.load(Ordering::Acquire) {
            return Err(DesktopError::Cancelled);
        }
        std::thread::sleep(FOREGROUND_SETTLE_POLL);
        foreground = unsafe { GetForegroundWindow() };
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(DesktopError::Cancelled);
    }
    win32_plan::activation_result(raw, accepted, foreground as usize)
}

fn enumerate_identities() -> Result<Vec<WindowIdentity>, DesktopError> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe { &mut *(data as *mut Vec<usize>) }.push(hwnd as usize);
        1
    }
    let windows = win32_plan::enumerate_windows(|out: &mut Vec<usize>| unsafe {
        EnumWindows(Some(collect), std::ptr::from_mut(out) as LPARAM)
    })?;
    // One process often has dozens of hidden windows.
    let mut processes = HashMap::new();
    Ok(windows
        .into_iter()
        .filter_map(|raw| {
            let hwnd = raw as HWND;
            let pid = process_id(hwnd)?;
            let (app, lifetime) = processes
                .entry(pid)
                .or_insert_with(|| (process_name(pid), process_start(pid)))
                .clone();
            Some(WindowIdentity {
                id: format!("{hwnd:p}"),
                app,
                process_id: Some(pid),
                lifetime,
            })
        })
        .collect())
}

/// Post what the X button sends. The program decides what to do with it, so
/// unsaved work still gets its question.
fn request_close(window: &WindowIdentity) -> Result<bool, DesktopError> {
    let hwnd = parse_hwnd_id(&window.id)
        .ok_or_else(|| DesktopError::InvalidInput("Invalid Windows window ID".into()))?
        as HWND;
    // Windows reuses window handles.
    if identity(hwnd).as_ref() != Some(window) {
        return Ok(false);
    }
    if window_class(hwnd).is_some_and(|class| {
        matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        )
    }) {
        return Err(DesktopError::InvalidInput(
            "This is the desktop or the taskbar, not a window that can close".into(),
        ));
    }
    if unsafe { IsWindowEnabled(hwnd) } == 0 {
        return Err(DesktopError::Unavailable(
            "A dialog in this window waits for an answer, so it cannot close yet".into(),
        ));
    }
    if unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_ACCESS_DENIED) => Err(DesktopError::Preflight(RefusalCode::ElevatedWindow)),
        Some(ERROR_INVALID_WINDOW_HANDLE) => Ok(false),
        _ => Err(DesktopError::Backend(format!("PostMessageW: {error}"))),
    }
}

/// Dropping the future stops work that has not started yet.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce(&AtomicBool) -> Result<T, DesktopError> + Send + 'static,
) -> Result<T, DesktopError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let _guard = CancelOnDrop(cancelled.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        if !tx.is_closed() && !cancelled.load(Ordering::Acquire) {
            let _ = tx.send(work(&cancelled));
        }
    });
    rx.await
        .map_err(|error| DesktopError::Backend(error.to_string()))?
}

pub(super) async fn list_windows() -> Result<Option<Vec<FocusCandidate>>, DesktopError> {
    blocking(|_| enumerate_visible_windows()).await.map(Some)
}

pub(super) async fn focus_window_by_id(id: &str) -> Result<bool, DesktopError> {
    let raw = parse_hwnd_id(id)
        .ok_or_else(|| DesktopError::InvalidInput(format!("Invalid Windows window ID: {id}")))?;
    let id = id.to_owned();
    blocking(move |cancelled| activate_hwnd(raw, &id, cancelled)).await
}

pub(super) async fn window_identities() -> Result<Vec<WindowIdentity>, DesktopError> {
    blocking(|_| enumerate_identities()).await
}

pub(super) async fn close_window(window: WindowIdentity) -> Result<bool, DesktopError> {
    blocking(move |_| request_close(&window)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hwnd_id_accepts_pointer_hex_and_rejects_zero_or_garbage() {
        assert_eq!(parse_hwnd_id("0x1a2b"), Some(0x1a2b));
        assert_eq!(parse_hwnd_id("0x0000000000010204"), Some(0x10204));
        assert_eq!(parse_hwnd_id("42"), Some(42));
        assert_eq!(parse_hwnd_id("0x0"), None);
        assert_eq!(parse_hwnd_id("not-a-handle"), None);
    }

    #[test]
    fn windows_enumeration_produces_process_and_class_names_for_own_window() {
        use std::ptr::{null, null_mut};
        use windows_sys::{
            Win32::Foundation::HANDLE,
            Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, SetPropW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_POPUP, WS_VISIBLE,
            },
            core::w,
        };

        struct TempWindow(HWND);
        impl Drop for TempWindow {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        DestroyWindow(self.0);
                    }
                }
            }
        }

        let create_window = |title: &str| -> TempWindow {
            let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    wide.as_ptr(),
                    WS_POPUP | WS_VISIBLE,
                    if title.is_empty() { -31_000 } else { -32_000 },
                    -32_000,
                    1,
                    1,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(
                !hwnd.is_null(),
                "CreateWindowExW failed: {}",
                std::io::Error::last_os_error()
            );
            TempWindow(hwnd)
        };

        let pid = std::process::id();
        let own_title = format!("* FlyDiveFocusEnumTest-{pid}");
        let pill_title = format!("FlyDiveFocusPillTest-{pid}");
        let own = create_window(&own_title);
        let before_popup = WindowSample::read().expect("sample before popup");
        let untitled = create_window("");
        let with_popup = WindowSample::read().expect("sample including popup");
        // A real, off-screen WS_EX_NOACTIVATE menu is valid only for frames
        // captured while it was present. Its title and keyboard focus are irrelevant.
        let popup = identity(untitled.0).unwrap();
        let _pixels = PhysicalPixels::enter().unwrap();
        let bounds = outer_bounds(untitled.0).unwrap();
        let point = (bounds.x, bounds.y);
        assert_eq!(before_popup.check(point, &popup), CheckResult::Changed);
        assert_eq!(with_popup.check(point, &popup), CheckResult::Matched);
        assert_eq!(with_popup.check((0, 0), &popup), CheckResult::Changed);
        let replaced = WindowIdentity {
            process_id: Some(0),
            ..popup
        };
        assert_eq!(with_popup.check(point, &replaced), CheckResult::Changed);
        drop(_pixels);
        let second = create_window(&own_title);
        let pill = create_window(&pill_title);
        unsafe {
            assert_ne!(
                SetPropW(pill.0, PILL_PROPERTY, 1usize as HANDLE),
                0,
                "SetPropW failed: {}",
                std::io::Error::last_os_error()
            );
        }

        let candidates = enumerate_visible_windows().expect("EnumWindows should succeed");
        let own_id = format!("{:p}", own.0);
        let second_id = format!("{:p}", second.0);
        assert_ne!(own_id, second_id);
        assert!(
            candidates
                .iter()
                .any(|c| c.id == second_id && c.title == own_title)
        );
        let found = candidates
            .iter()
            .find(|c| c.id == own_id)
            .unwrap_or_else(|| {
                panic!("expected own test window {own_id} ({own_title}) in {candidates:?}")
            });
        let expected_exe = std::env::current_exe()
            .ok()
            .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .expect("current test executable should have a filename");
        assert_eq!(found.title, own_title);
        assert!(
            found
                .app
                .as_deref()
                .is_some_and(|app| app.eq_ignore_ascii_case(&expected_exe)),
            "expected executable basename {expected_exe:?}, got {:?}",
            found.app
        );
        assert_eq!(found.class.as_deref(), Some("Static"));
        assert!(window_title(untitled.0).is_empty());
        let all = enumerate_identities().expect("EnumWindows should succeed");
        let ours = |hwnd: HWND| all.iter().find(|w| w.id == format!("{hwnd:p}"));
        assert!(ours(untitled.0).is_some());
        let mut shown = crate::desktop::WindowInfo {
            id: own_id.clone(),
            title: String::new(),
            app: None,
            editable: None,
            bounds: outer_bounds(own.0),
        };
        assert_eq!(window_stayed(&shown), Some(true));
        shown.bounds.as_mut().unwrap().x += 1;
        assert_eq!(window_stayed(&shown), Some(false));
        // A handle that now belongs to another process is never closed.
        let mut reused = ours(own.0).unwrap().clone();
        reused.lifetime = Some("1".into());
        assert!(!request_close(&reused).unwrap());
        assert_eq!(
            app_coverage(outer_bounds(untitled.0).unwrap(), &[expected_exe]),
            AppCoverage::Excluded
        );

        let pill_id = format!("{:p}", pill.0);
        assert!(
            !candidates.iter().any(|c| c.id == pill_id),
            "PILL_PROPERTY window {pill_id} must be excluded from enumeration"
        );
    }
}
