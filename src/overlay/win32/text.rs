//! Native text boxes over the HUD: the command box and the answer label.
//! A layered bitmap cannot hold a control, so each box is its own popup. EDIT
//! brings selection, word movement, undo, scrolling and input methods.

use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    time::Duration,
};

use windows_sys::{
    Win32::{
        Foundation::{
            COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, GlobalFree, HWND, LPARAM, LRESULT,
            RECT, SetLastError, WPARAM,
        },
        Graphics::Gdi::*,
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        },
        UI::{
            Controls::{EM_REPLACESEL, EM_SETIMESTATUS, EM_SETMARGINS, EM_SETSEL},
            Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus, VK_CONTROL},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use super::{UiInput, backend, emit};
use crate::desktop::win32::{PILL_PROPERTY, exclude_from_capture, gdi::Dib, is_own_input};
use crate::overlay::{AnswerLabel, Rect, ResultOf};

const CLASS: PCWSTR = w!("FlyDive.Text");
const CF_UNICODETEXT: u32 = 13;
const CTRL_A: WPARAM = 1;
const CTRL_C: WPARAM = 3;
const CTRL_BACKSPACE: WPARAM = 0x7f;
// COLORREF is 0x00BBGGRR. The same ink, hint and background as the HUD.
const INK: COLORREF = 0x00ea_f1f4;
const HINT: COLORREF = 0x00b8_bfc2;
const COAL: COLORREF = 0x0018_1514;

#[derive(Default)]
struct State {
    /// EDIT's own window procedure.
    original: WNDPROC,
    background: HBRUSH,
    editor: HWND,
    placeholder: Vec<u16>,
    click_hint: Vec<u16>,
    label: HWND,
    label_text: HWND,
    face: Option<Dib>,
    copy: Option<Rect>,
    close: Option<Rect>,
    /// Where the keyboard was before the person clicked the label.
    previous: HWND,
    copied: bool,
}

thread_local! {
    // Window procedures run inside many calls below. Never hold a borrow
    // across one of them.
    static STATE: RefCell<State> = RefCell::default();
}

/// One popup with one EDIT control in it.
pub(super) struct TextBox {
    pub hwnd: HWND,
    pub text: HWND,
    font: HFONT,
    scale: f32,
    pub on: bool,
}

impl TextBox {
    pub fn editor(owner: HWND) -> ResultOf<Self> {
        let field = Self::new(owner, ES_AUTOHSCROLL as u32)?;
        STATE.with_borrow_mut(|s| s.editor = field.text);
        unsafe {
            // Leaving the box finishes a pending composition into the draft.
            SendMessageW(
                field.text,
                EM_SETIMESTATUS,
                EMSIS_COMPOSITIONSTRING as WPARAM,
                EIMES_COMPLETECOMPSTRKILLFOCUS as LPARAM,
            );
        }
        Ok(field)
    }

    pub fn label() -> ResultOf<Self> {
        let field = Self::new(
            null_mut(),
            (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
        )?;
        STATE.with_borrow_mut(|s| {
            s.label = field.hwnd;
            s.label_text = field.text;
        });
        Ok(field)
    }

    fn new(owner: HWND, style: u32) -> ResultOf<Self> {
        let failed = || backend(io::Error::last_os_error());
        let extended = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        unsafe {
            let module = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(popup),
                hInstance: module,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(failed());
            }
            if STATE.with_borrow(|s| s.background.is_null()) {
                let brush = CreateSolidBrush(COAL);
                STATE.with_borrow_mut(|s| s.background = brush);
            }
            let hwnd = CreateWindowExW(
                extended,
                CLASS,
                null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                owner,
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                return Err(failed());
            }
            let mut field = Self {
                hwnd,
                text: null_mut(),
                font: null_mut(),
                scale: 0.,
                on: false,
            };
            // Before layering, as Layer::create explains.
            if !exclude_from_capture(hwnd) {
                tracing::warn!("A HUD text box cannot be excluded from capture");
            }
            // Layered with one opacity keeps child controls, and lets
            // WS_EX_TRANSPARENT pass clicks to other programs.
            SetLastError(0);
            if SetWindowLongW(hwnd, GWL_EXSTYLE, (extended | WS_EX_LAYERED) as i32) == 0
                && GetLastError() != 0
                || SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0
            {
                return Err(failed());
            }
            field.text = CreateWindowExW(
                0,
                w!("EDIT"),
                null(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                1,
                1,
                hwnd,
                null_mut(),
                module,
                null(),
            );
            if field.text.is_null() {
                return Err(failed());
            }
            let original =
                SetWindowLongPtrW(field.text, GWLP_WNDPROC, control as *const () as isize);
            if original == 0 {
                return Err(failed());
            }
            STATE.with_borrow_mut(|s| {
                s.original = std::mem::transmute::<isize, WNDPROC>(original);
            });
            for window in [field.hwnd, field.text] {
                if SetPropW(window, PILL_PROPERTY, window) == 0 {
                    return Err(failed());
                }
            }
            field.rescale(1.)?;
            Ok(field)
        }
    }

    fn rescale(&mut self, scale: f32) -> ResultOf<()> {
        if self.scale == scale {
            return Ok(());
        }
        unsafe {
            let font = CreateFontW(
                -(14. * scale).round() as i32,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
            if font.is_null() {
                return Err(backend(io::Error::last_os_error()));
            }
            SendMessageW(self.text, WM_SETFONT, font as WPARAM, 1);
            // A new font brings its own margins back.
            SendMessageW(
                self.text,
                EM_SETMARGINS,
                (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
                0,
            );
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            self.font = font;
        }
        self.scale = scale;
        Ok(())
    }

    /// Run `f` with a screen context that has this box's font.
    fn with_font<T>(&self, f: impl FnOnce(HDC) -> T) -> ResultOf<T> {
        unsafe {
            let dc = GetDC(null_mut());
            if dc.is_null() {
                return Err(backend(io::Error::last_os_error()));
            }
            let previous = SelectObject(dc, self.font);
            let result = f(dc);
            SelectObject(dc, previous);
            ReleaseDC(null_mut(), dc);
            Ok(result)
        }
    }

    /// Wrapped size, by the same rules EDIT uses to draw it.
    pub fn measure(&mut self, text: &str, scale: f32, width: u32) -> ResultOf<(u32, u32)> {
        self.rescale(scale)?;
        let units: Vec<u16> = crlf(text).encode_utf16().collect();
        let mut r = RECT {
            right: width as i32,
            ..Default::default()
        };
        self.with_font(|dc| unsafe {
            DrawTextW(
                dc,
                units.as_ptr(),
                units.len() as i32,
                &mut r,
                DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
            )
        })?;
        // One spare pixel: EDIT wraps a line that exactly fills its width.
        Ok(((r.right as u32 + 1).min(width), r.bottom as u32))
    }

    fn put(&self, bounds: Rect, text: Rect) -> ResultOf<()> {
        let moved = unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                bounds.x,
                bounds.y,
                bounds.width as i32,
                bounds.height as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            ) != 0
                && MoveWindow(
                    self.text,
                    text.x,
                    text.y,
                    text.width as i32,
                    text.height as i32,
                    1,
                ) != 0
        };
        if !moved {
            return Err(backend(io::Error::last_os_error()));
        }
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
        Ok(())
    }

    /// Cover the drawn field. The caret, selection and text stay as they were.
    pub fn place_editor(&mut self, field: super::EditorField<'_>) -> ResultOf<()> {
        self.rescale(field.scale)?;
        let mut metrics = TEXTMETRICW::default();
        self.with_font(|dc| unsafe { GetTextMetricsW(dc, &mut metrics) })?;
        let height = (metrics.tmHeight as u32).min(field.bounds.height);
        STATE.with_borrow_mut(|s| {
            s.placeholder = field.placeholder.encode_utf16().collect();
            s.click_hint = field.click_hint.encode_utf16().collect();
        });
        self.put(
            field.bounds,
            Rect {
                x: 0,
                y: ((field.bounds.height - height) / 2) as i32,
                width: field.bounds.width,
                height,
            },
        )
    }

    pub fn place_label(&mut self, label: &AnswerLabel<'_>) -> ResultOf<()> {
        self.rescale(label.scale)?;
        let mut face = Dib::new(label.bounds.width, label.bounds.height).map_err(backend)?;
        let whole = Rect {
            x: 0,
            y: 0,
            ..label.bounds
        };
        face.upload_rects(label.face.data(), &[whole])
            .map_err(backend)?;
        STATE.with_borrow_mut(|s| {
            s.face = Some(face);
            s.copy = Some(label.copy);
            s.close = Some(label.close);
        });
        // Setting equal text would drop the person's selection.
        let wanted = crlf(label.text);
        if contents(self.text) != wanted {
            set_contents(self.text, &wanted);
        }
        self.put(label.bounds, label.body)?;
        unsafe {
            let corner = (18. * label.scale).round() as i32;
            let region = CreateRoundRectRgn(
                0,
                0,
                label.bounds.width as i32 + 1,
                label.bounds.height as i32 + 1,
                corner,
                corner,
            );
            // Windows owns the region once this succeeds.
            if SetWindowRgn(self.hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
        }
        if !label.interactive {
            leave_label();
        }
        self.passthrough(!label.interactive)
    }

    fn passthrough(&self, pass: bool) -> ResultOf<()> {
        unsafe {
            let style = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            let next = if pass {
                style | WS_EX_TRANSPARENT
            } else {
                style & !WS_EX_TRANSPARENT
            };
            SetLastError(0);
            if SetWindowLongW(self.hwnd, GWL_EXSTYLE, next as i32) == 0 && GetLastError() != 0 {
                return Err(backend(io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    pub fn show(&self, visible: bool) {
        let command = if visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
        unsafe { ShowWindow(self.hwnd, command) };
    }

    pub fn clear(&self) {
        set_contents(self.text, "");
    }

    /// False when Windows refused. The box then says to click it, and a click
    /// brings the keyboard.
    pub fn focus(&self) -> bool {
        let focused = activate(self.hwnd)
            && unsafe {
                SetFocus(self.text);
                GetFocus() == self.text
            };
        if !focused {
            tracing::warn!("Windows did not give the command box the keyboard");
        }
        focused
    }
}

/// Windows often refuses, such as while the person types in another program.
fn activate(window: HWND) -> bool {
    #[cfg(test)]
    if tests::REFUSE.get() {
        return false;
    }
    unsafe { GetForegroundWindow() == window || SetForegroundWindow(window) != 0 }
}

impl Drop for TextBox {
    fn drop(&mut self) {
        unsafe {
            for window in [self.text, self.hwnd] {
                RemovePropW(window, PILL_PROPERTY);
            }
            DestroyWindow(self.hwnd);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

/// The window to return to when the command box opens over a focused label.
pub(super) fn behind_label(foreground: HWND) -> HWND {
    STATE.with_borrow(|s| {
        if foreground == s.label && !s.previous.is_null() {
            s.previous
        } else {
            foreground
        }
    })
}

/// The command box closed. A later "give the keyboard back" must skip it.
pub(super) fn replace_previous(closed: HWND, target: HWND) {
    STATE.with_borrow_mut(|s| {
        if s.previous == closed {
            s.previous = target;
        }
    });
}

/// Selecting in the label is not leaving the command box.
pub(super) fn label_focused() -> bool {
    let focus = unsafe { GetFocus() };
    !focus.is_null() && STATE.with_borrow(|s| s.label_text == focus)
}

pub(super) fn reset() {
    let brush = STATE.with_borrow_mut(std::mem::take).background;
    if !brush.is_null() {
        unsafe { DeleteObject(brush) };
    }
}

/// Give the keyboard back to whatever had it before the label was clicked.
pub(super) fn leave_label() {
    let (label, previous, editor) = STATE.with_borrow_mut(|s| {
        s.copied = false;
        (
            s.label,
            std::mem::replace(&mut s.previous, null_mut()),
            s.editor,
        )
    });
    unsafe {
        // If the person already moved on, honor that choice.
        if label.is_null() || GetForegroundWindow() != label || IsWindow(previous) == 0 {
            return;
        }
        SetForegroundWindow(previous);
        if GetParent(editor) == previous {
            SetFocus(editor);
        }
    }
}

fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn contents(window: HWND) -> String {
    unsafe {
        let mut units = vec![0u16; GetWindowTextLengthW(window) as usize + 1];
        let length = GetWindowTextW(window, units.as_mut_ptr(), units.len() as i32);
        String::from_utf16_lossy(&units[..length as usize])
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn set_contents(window: HWND, text: &str) {
    unsafe { SetWindowTextW(window, wide(text).as_ptr()) };
}

/// Replace the selection as one undoable step.
fn insert(window: HWND, text: &str) {
    unsafe { SendMessageW(window, EM_REPLACESEL, 1, wide(text).as_ptr() as LPARAM) };
}

/// The command box has one line, so line breaks and tabs become spaces.
fn pasted_line(units: &[u16]) -> String {
    // shortcut: a paste stops at 10,000 characters, raise it if commands get longer.
    const MAX_CHARS: usize = 10_000;
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
        .trim_matches(['\r', '\n'])
        .replace("\r\n", " ")
        .replace(['\r', '\n', '\t'], " ")
        .chars()
        .take(MAX_CHARS)
        .collect()
}

struct Clipboard;

impl Clipboard {
    fn open(window: HWND) -> io::Result<Self> {
        // Another program can hold the clipboard for a moment.
        for attempt in 0..5 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self);
            }
        }
        Err(io::Error::last_os_error())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

fn clipboard_units(window: HWND) -> Option<Vec<u16>> {
    let _open = Clipboard::open(window).ok()?;
    unsafe {
        let memory = GetClipboardData(CF_UNICODETEXT);
        if memory.is_null() {
            return None;
        }
        let units = GlobalLock(memory).cast::<u16>();
        if units.is_null() {
            return None;
        }
        let copy = std::slice::from_raw_parts(units, GlobalSize(memory) / 2).to_vec();
        GlobalUnlock(memory);
        Some(copy)
    }
}

pub(super) fn copy(window: HWND, text: &str) -> ResultOf<()> {
    let units = wide(&crlf(text));
    let failed = || backend(io::Error::last_os_error());
    let _open = Clipboard::open(window).map_err(backend)?;
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        if memory.is_null() {
            return Err(failed());
        }
        let target = GlobalLock(memory).cast::<u16>();
        if target.is_null() {
            let error = failed();
            GlobalFree(memory);
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
        GlobalUnlock(memory);
        // Windows owns the memory once SetClipboardData succeeds.
        if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT, memory).is_null() {
            let error = failed();
            GlobalFree(memory);
            return Err(error);
        }
    }
    Ok(())
}

unsafe extern "system" fn popup(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let label = STATE.with_borrow(|s| s.label == hwnd);
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        // Windows can hand the popup the focus its text box should have.
        WM_SETFOCUS => {
            let text = STATE.with_borrow(|s| if label { s.label_text } else { s.editor });
            unsafe { SetFocus(text) };
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => unsafe {
            SetTextColor(wp as HDC, INK);
            SetBkColor(wp as HDC, COAL);
            return STATE.with_borrow(|s| s.background) as LRESULT;
        },
        WM_ERASEBKGND => return 1,
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            STATE.with_borrow_mut(|s| {
                let face = s.face.as_ref().filter(|_| label);
                if face.is_none_or(|face| !face.paint(dc)) {
                    FillRect(dc, &paint.rcPaint, s.background);
                }
            });
            EndPaint(hwnd, &paint);
        },
        WM_COMMAND if (wp >> 16) as u32 == EN_CHANGE => {
            let editor = lp as HWND;
            if STATE.with_borrow(|s| s.editor == editor) {
                emit(UiInput::Draft(contents(editor)));
                // The placeholder comes and goes with the first character.
                unsafe { InvalidateRect(editor, null(), 1) };
            }
        }
        WM_LBUTTONDOWN if label && !is_own_input() => {
            let (x, y) = (i32::from(lp as i16), i32::from((lp >> 16) as i16));
            let (copy, close) = STATE.with_borrow(|s| (s.copy, s.close));
            // Unlike Stop or Confirm these decide nothing, so they need no
            // proof of a hardware press.
            if close.is_some_and(|b| b.contains(x, y)) {
                emit(UiInput::AnswerClose);
            } else if copy.is_some_and(|b| b.contains(x, y)) {
                emit(UiInput::AnswerCopy);
            }
        }
        WM_CLOSE if !label => emit(UiInput::Escape),
        WM_CLOSE => return 0,
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

unsafe extern "system" fn control(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (original, editor) = STATE.with_borrow(|s| (s.original, s.editor == hwnd));
    let default = || unsafe { CallWindowProcW(original, hwnd, msg, wp, lp) };
    match msg {
        // FlyDive's own keys and clicks never edit, submit or select here.
        WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST if is_own_input() => 0,
        // The standard menu runs its own loop, which would freeze Stop.
        WM_RBUTTONDOWN | WM_RBUTTONUP | WM_CONTEXTMENU => 0,
        WM_LBUTTONDOWN if !editor => {
            unsafe {
                let popup = GetParent(hwnd);
                let foreground = GetForegroundWindow();
                if foreground != popup {
                    STATE.with_borrow_mut(|s| s.previous = foreground);
                    SetForegroundWindow(popup);
                }
            }
            default()
        }
        WM_LBUTTONDOWN if unsafe { GetForegroundWindow() } != unsafe { GetParent(hwnd) } => {
            // Coming back to the open command box from the label.
            unsafe { SetForegroundWindow(GetParent(hwnd)) };
            default()
        }
        WM_CHAR => match wp {
            CTRL_A => {
                unsafe { SendMessageW(hwnd, EM_SETSEL, 0, -1) };
                0
            }
            CTRL_C if !editor => {
                STATE.with_borrow_mut(|s| s.copied = true);
                default()
            }
            0x0d if editor => {
                emit(UiInput::Enter);
                0
            }
            0x1b if editor => {
                emit(UiInput::Escape);
                0
            }
            0x1b => {
                leave_label();
                0
            }
            // EDIT would beep, or insert a box for Ctrl+Backspace.
            0x09 | 0x0a | 0x0d | CTRL_BACKSPACE => 0,
            _ => default(),
        },
        // Return the keyboard once Ctrl+C is released, so that no key of the
        // shortcut reaches the program behind.
        WM_KEYUP if !editor => {
            let result = default();
            let held = |key: u16| unsafe { GetKeyState(i32::from(key)) } < 0;
            if STATE.with_borrow(|s| s.copied) && !held(VK_CONTROL) && !held(u16::from(b'C')) {
                leave_label();
            }
            result
        }
        // EDIT stops at the first line break. Read the clipboard only here.
        WM_PASTE if editor => {
            if let Some(units) = clipboard_units(hwnd) {
                insert(hwnd, &pasted_line(&units));
            }
            0
        }
        // The hint depends on who has the keyboard.
        WM_SETFOCUS | WM_KILLFOCUS if editor => {
            let result = default();
            unsafe { InvalidateRect(hwnd, null(), 1) };
            result
        }
        WM_PAINT if editor => {
            let result = default();
            if unsafe { GetWindowTextLengthW(hwnd) } == 0 {
                draw_placeholder(hwnd);
            }
            result
        }
        _ => default(),
    }
}

fn draw_placeholder(window: HWND) {
    // Without the keyboard, what the person types goes to another program.
    let typing = unsafe { GetFocus() } == window;
    let hint = STATE.with_borrow(|s| {
        if typing {
            s.placeholder.clone()
        } else {
            s.click_hint.clone()
        }
    });
    unsafe {
        let mut area = RECT::default();
        GetClientRect(window, &mut area);
        let dc = GetDC(window);
        let font = SendMessageW(window, WM_GETFONT, 0, 0) as HGDIOBJ;
        let previous = SelectObject(dc, font);
        HideCaret(window);
        SetTextColor(dc, HINT);
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(
            dc,
            hint.as_ptr(),
            hint.len() as i32,
            &mut area,
            DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        ShowCaret(window);
        SelectObject(dc, previous);
        ReleaseDC(window, dc);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PENDING, Windows};
    use super::*;
    use crate::overlay::{EditorField, Surfaces, win32::ONE_HUD};
    use tiny_skia::Pixmap;
    use windows_sys::Win32::UI::Controls::EM_GETSEL;

    thread_local! {
        pub static REFUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn drafts() -> Vec<String> {
        PENDING
            .with_borrow_mut(|s| std::mem::take(&mut s.inputs))
            .into_iter()
            .filter_map(|input| match input {
                UiInput::Draft(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Characters as an input method or keyboard delivers them.
    fn keys(window: HWND, text: &str) {
        for unit in text.encode_utf16() {
            unsafe { SendMessageW(window, WM_CHAR, WPARAM::from(unit), 0) };
        }
    }

    fn selection(window: HWND) -> (u32, u32) {
        let (mut start, mut end) = (0u32, 0u32);
        unsafe {
            SendMessageW(
                window,
                EM_GETSEL,
                &raw mut start as WPARAM,
                &raw mut end as LPARAM,
            )
        };
        (start, end)
    }

    /// The guard comes first, so that it goes last.
    fn editor() -> (tokio::sync::MutexGuard<'static, ()>, Windows) {
        let alone = ONE_HUD.blocking_lock();
        let mut windows = Windows::new().unwrap();
        windows
            .show_editor(Some(EditorField {
                bounds: Rect {
                    x: 40,
                    y: 40,
                    width: 200,
                    height: 32,
                },
                scale: 1.,
                placeholder: "Nhập lệnh",
                click_hint: "Bấm vào để gõ",
            }))
            .unwrap();
        (alone, windows)
    }

    #[test]
    fn typing_replaces_the_selection_and_survives_unikey_corrections() {
        let (_alone, windows) = editor();
        let text = windows.editor.text;
        // UniKey types "dd", then one Backspace per old letter, then "đ".
        keys(text, "d");
        keys(text, "\u{8}đ");
        keys(text, "ie");
        keys(text, "\u{8}\u{8}iệ");
        keys(text, "n thoại 🌊");
        assert_eq!(contents(text), "điện thoại 🌊");
        assert_eq!(drafts().last().unwrap(), "điện thoại 🌊");
        // One Backspace removes the whole surrogate pair.
        keys(text, "\u{8}");
        assert_eq!(contents(text), "điện thoại ");
        keys(text, "\u{1}");
        assert_eq!(selection(text), (0, 11));
        keys(text, "m");
        assert_eq!(contents(text), "m");
        // EDIT keeps one undo step, which includes the Backspace before it.
        unsafe { SendMessageW(text, WM_UNDO, 0, 0) };
        assert_eq!(contents(text), "điện thoại 🌊");
    }

    #[test]
    fn a_paste_replaces_the_selection_with_one_line() {
        let (_alone, windows) = editor();
        let text = windows.editor.text;
        keys(text, "gửi  nhé");
        unsafe { SendMessageW(text, EM_SETSEL, 4, 4) };
        let units: Vec<u16> = "Phương\r\nAn\tBình\n\0rác".encode_utf16().collect();
        insert(text, &pasted_line(&units));
        assert_eq!(contents(text), "gửi Phương An Bình nhé");
        unsafe { SendMessageW(text, EM_SETSEL, 4, 18) };
        insert(text, "Lan");
        assert_eq!(contents(text), "gửi Lan nhé");
        assert_eq!(pasted_line(&[]), "");
        assert_eq!(pasted_line(&vec![65; 20_000]).len(), 10_000);
    }

    #[test]
    fn enter_and_escape_leave_the_draft_and_caret_in_place() {
        let (_alone, mut windows) = editor();
        let text = windows.editor.text;
        keys(text, "open mail");
        unsafe { SendMessageW(text, EM_SETSEL, 2, 5) };
        PENDING.with_borrow_mut(|s| s.inputs.clear());
        keys(text, "\r\u{1b}\t");
        PENDING.with_borrow_mut(|s| {
            assert!(matches!(
                s.inputs.as_slice(),
                [UiInput::Enter, UiInput::Escape]
            ));
            s.inputs.clear();
        });
        // Closed and opened again, as after a click outside.
        windows.show_editor(None).unwrap();
        windows
            .show_editor(Some(EditorField {
                bounds: Rect {
                    x: 90,
                    y: 90,
                    width: 200,
                    height: 32,
                },
                scale: 1.5,
                placeholder: "",
                click_hint: "",
            }))
            .unwrap();
        assert_eq!(contents(text), "open mail");
        assert_eq!(selection(text), (2, 5));
        windows.clear_editor();
        assert_eq!(contents(text), "");
    }

    #[test]
    fn a_refused_keyboard_leaves_the_box_open_until_it_is_clicked() {
        let (_alone, mut windows) = editor();
        REFUSE.set(true);
        // Not shown for real, so the test takes no focus from the person.
        windows.visible = true;
        windows.set_editing(true).unwrap();
        for _ in 0..2 {
            assert!(windows.poll().unwrap().is_empty());
        }
        assert!(windows.target.is_some());
        // Once it had the keyboard, losing it closes the box as before.
        windows.typing = true;
        assert!(matches!(
            windows.poll().unwrap().as_slice(),
            [UiInput::FocusLost]
        ));
        assert!(windows.target.is_none() && !windows.typing);
        windows.visible = false;
    }

    fn label(windows: &mut Windows, interactive: bool) -> Rect {
        let size = windows.text_size("dòng một\ndòng hai", 1., 320).unwrap();
        let bounds = Rect {
            x: 60,
            y: 60,
            width: size.0 + 72,
            height: size.1 + 12,
        };
        let (body, copy, close) = crate::overlay::answer::parts((bounds.width, bounds.height), 1.);
        windows
            .show_answer(Some(AnswerLabel {
                bounds,
                scale: 1.,
                face: &Pixmap::new(bounds.width, bounds.height).unwrap(),
                text: "dòng một\ndòng hai",
                body,
                copy,
                close,
                interactive,
            }))
            .unwrap();
        bounds
    }

    #[test]
    fn the_label_is_read_only_and_a_running_command_clicks_through_it() {
        let _alone = ONE_HUD.blocking_lock();
        let mut windows = Windows::new().unwrap();
        label(&mut windows, true);
        let (popup, text) = (windows.label.hwnd, windows.label.text);
        let transparent =
            || unsafe { GetWindowLongW(popup, GWL_EXSTYLE) } as u32 & WS_EX_TRANSPARENT != 0;
        assert!(!transparent());
        keys(text, "x\u{8}");
        assert_eq!(contents(text), "dòng một\r\ndòng hai");
        keys(text, "\u{1}");
        let all = selection(text);
        assert_eq!(all, (0, 18));
        // A repaint or a state change keeps what the person selected.
        label(&mut windows, false);
        assert!(transparent());
        assert_eq!(selection(text), all);
        assert!(
            windows.capture_excluded().unwrap()
                || windows.exclusion != super::super::Exclusion::All
        );
    }

    #[test]
    fn a_plain_click_presses_the_two_buttons_and_nothing_else() {
        let _alone = ONE_HUD.blocking_lock();
        let mut windows = Windows::new().unwrap();
        let bounds = label(&mut windows, true);
        let (_, copy, close) = crate::overlay::answer::parts((bounds.width, bounds.height), 1.);
        PENDING.with_borrow_mut(|s| s.inputs.clear());
        let press = |x: i32, y: i32| unsafe {
            SendMessageW(
                windows.label.hwnd,
                WM_LBUTTONDOWN,
                0,
                (y << 16 | x) as LPARAM,
            )
        };
        press(2, 2);
        for button in [copy, close] {
            press(
                button.x + button.width as i32 / 2,
                button.y + button.height as i32 / 2,
            );
        }
        PENDING.with_borrow_mut(|s| {
            assert!(matches!(
                s.inputs.as_slice(),
                [UiInput::AnswerCopy, UiInput::AnswerClose]
            ));
            s.inputs.clear();
        });
    }

    /// Saves and restores the clipboard, and needs one that holds only text.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn copy_and_paste_round_trip_through_the_real_clipboard() {
        let (_alone, mut windows) = editor();
        let owner = windows.canvas.hwnd;
        let saved = clipboard_units(owner).expect("a clipboard that holds text");
        let saved = &saved[..saved.iter().position(|u| *u == 0).unwrap_or(saved.len())];
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            label(&mut windows, true);
            let (label, editor) = (windows.label.text, windows.editor.text);
            let tell = |window, message| unsafe { SendMessageW(window, message, 0, 0) };
            // Never print a mismatch: it can hold the person's clipboard.
            let holds = |text: &str| assert!(contents(editor) == text, "not {text:?}");
            keys(label, "\u{1}");
            tell(label, WM_COPY);
            tell(editor, WM_PASTE);
            holds("dòng một dòng hai");
            keys(editor, "\u{1}");
            tell(editor, WM_CUT);
            holds("");
            tell(editor, WM_PASTE);
            tell(editor, WM_PASTE);
            holds("dòng một dòng haidòng một dòng hai");
            copy(owner, "cả câu trả lời").unwrap();
            keys(editor, "\u{1}");
            tell(editor, WM_PASTE);
            holds("cả câu trả lời");
        }));
        copy(owner, &String::from_utf16_lossy(saved)).unwrap();
        result.unwrap();
    }
}
