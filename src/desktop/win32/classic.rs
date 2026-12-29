//! Classic text boxes, which UI Automation does not always describe, and the
//! Run box, whose Enter starts whatever it holds.

use std::ptr::null_mut;

use windows_sys::Win32::{
    Foundation::{GetLastError, HWND, LPARAM, POINT, SetLastError, WPARAM},
    UI::{Controls::EM_GETPASSWORDCHAR, WindowsAndMessaging::*},
};

use super::{PhysicalPixels, focus, window_class};

/// Programs with the "Run" or "Create new task" box of Windows.
const RUN_BOX_APPS: [&str; 2] = ["explorer.exe", "taskmgr.exe"];
use crate::desktop::RunBox;

const REPLY_MS: u32 = 50;

fn ask(window: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> Option<usize> {
    let mut reply = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            window,
            message,
            wp,
            lp,
            SMTO_ABORTIFHUNG,
            REPLY_MS,
            &mut reply,
        )
    };
    (ok != 0).then_some(reply)
}

fn child(parent: HWND, class: &str) -> Option<HWND> {
    let class: Vec<u16> = class.encode_utf16().chain([0]).collect();
    let window = unsafe { FindWindowExW(parent, null_mut(), class.as_ptr(), std::ptr::null()) };
    (!window.is_null()).then_some(window)
}

fn keyboard_focus() -> Option<HWND> {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetGUIThreadInfo(0, &mut gui) } != 0 && !gui.hwndFocus.is_null())
        .then_some(gui.hwndFocus)
}

/// Whether a standard text box hides what is typed. None when it does not say,
/// and for any other window.
fn hides_text(text_box: HWND) -> Option<bool> {
    if !window_class(text_box)?.eq_ignore_ascii_case("edit") {
        return None;
    }
    let style = unsafe {
        SetLastError(0);
        GetWindowLongW(text_box, GWL_STYLE)
    };
    if style == 0 && unsafe { GetLastError() } != 0 {
        return None;
    }
    let mask = ask(text_box, EM_GETPASSWORDCHAR, 0, 0)?;
    Some(style & ES_PASSWORD != 0 || mask != 0)
}

/// Whether the window with the keyboard hides what is typed.
pub(crate) fn focused_password() -> Option<bool> {
    let focus = keyboard_focus()?;
    let hides = hides_text(focus)?;
    (keyboard_focus() == Some(focus)).then_some(hides)
}

fn text(text_box: HWND) -> Option<String> {
    let mut text = [0u16; 4096];
    let len = ask(
        text_box,
        WM_GETTEXT,
        text.len(),
        text.as_mut_ptr() as LPARAM,
    )?;
    // A full buffer can be the start of something longer.
    (len + 1 < text.len()).then(|| String::from_utf16_lossy(&text[..len]))
}

fn run_text_box(dialog: HWND) -> Option<HWND> {
    if window_class(dialog)? != "#32770" {
        return None;
    }
    child(child(dialog, "ComboBox")?, "Edit")
}

pub(super) fn run_box(press: Option<(i32, i32)>) -> Option<RunBox> {
    let dialog = match press {
        None => unsafe { GetForegroundWindow() },
        Some((x, y)) => {
            let _pixels = PhysicalPixels::enter().ok()?;
            let hit = unsafe { WindowFromPoint(POINT { x, y }) };
            if hit.is_null() || unsafe { GetDlgCtrlID(hit) } != IDOK {
                return None;
            }
            unsafe { GetAncestor(hit, GA_ROOT) }
        }
    };
    let text_box = run_text_box(dialog)?;
    let app = focus::process_id(dialog).and_then(focus::process_name)?;
    if !RUN_BOX_APPS.iter().any(|run| app.eq_ignore_ascii_case(run)) {
        return None;
    }
    Some(RunBox {
        command: text(text_box).unwrap_or_default(),
        field: keyboard_focus() == Some(text_box),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::{Win32::UI::Controls::EM_SETPASSWORDCHAR, core::w};

    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    // Never visible, so it takes neither the screen nor the keyboard.
    fn create(class: windows_sys::core::PCWSTR, style: u32, parent: HWND) -> HWND {
        let window = unsafe {
            CreateWindowExW(
                0,
                class,
                w!(""),
                style | if parent.is_null() { WS_POPUP } else { WS_CHILD },
                0,
                0,
                100,
                100,
                parent,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!window.is_null());
        window
    }

    #[test]
    fn a_text_box_says_whether_it_hides_its_text() {
        let dialog = Window(create(w!("#32770"), 0, null_mut()));
        assert!(run_text_box(dialog.0).is_none());
        let secret = create(w!("Edit"), ES_PASSWORD as u32, dialog.0);
        assert_eq!(hides_text(secret), Some(true));
        let masked = create(w!("Edit"), 0, dialog.0);
        assert_eq!(hides_text(masked), Some(false));
        ask(masked, EM_SETPASSWORDCHAR, '*' as usize, 0).unwrap();
        assert_eq!(hides_text(masked), Some(true));

        // As in the Run box: the text box is inside of a combo box.
        let combo = create(w!("ComboBox"), CBS_DROPDOWN as u32, dialog.0);
        let inside = run_text_box(dialog.0).unwrap();
        assert_eq!(hides_text(inside), Some(false));
        let command: Vec<u16> = "cmd /c \u{1ea1}\0".encode_utf16().collect();
        ask(inside, WM_SETTEXT, 0, command.as_ptr() as LPARAM).unwrap();
        assert_eq!(text(inside).as_deref(), Some("cmd /c \u{1ea1}"));

        // No other control answers.
        for other in [combo, create(w!("Button"), 0, dialog.0)] {
            assert_eq!(hides_text(other), None);
        }
    }
}
