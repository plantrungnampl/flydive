//! Interaction checks for a live document, a folder row and the keyboard target.
//! Session-local only. No field values, control names or paths go to the ledger.

use super::{Action, ControlError, DesktopError, Observation, RefusalCode, SurfaceKind, Update, gate, work::Work};
use crate::desktop::{FocusKind, FocusedDialog, Rect, WindowIdentity, WindowInfo};
use std::sync::{Arc, Mutex};

/// Explorer's address bar also runs commands. Accept only absolute filesystem
/// locations when the model types there. A folder name belongs in the inline editor.
pub(crate) fn folder_path(text: &str) -> bool {
    if text.trim() != text || text.chars().any(char::is_control)
        || text.contains(['"', '<', '>', '|', '?', '*', '%', '/']) {
        return false;
    }
    let rest = if let Some(share) = text.strip_prefix(r"\\") {
        let Some((host, path)) = share.split_once('\\') else { return false };
        if host.is_empty() || host == "." || host == ".." || host.contains([':', ' '])
            || path.is_empty() || path.starts_with('\\') { return false; }
        path
    } else if matches!(text.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]) {
        &text[3..]
    } else {
        return false;
    };
    !rest.contains(':') && !rest.split('\\').any(|s| matches!(s, "." | "..") || s.ends_with(['.', ' ']))
}

// Fixed feedback only. These messages can travel back to the planner.
pub(super) const DOCUMENT: &str = "This is document content, not a live control. Read or scroll the instructions. Find the real application before acting; do not click a picture of a button.";
const FIELD: &str = "The File Explorer field is missing or has the wrong focus. Nothing was typed. For a name, select the correct row and use F2. Inspect the inline editor before typing. Do not type a name into the address bar.";
const MENU: &str = "A menu is open. Nothing was typed. Choose the intended menu item or close the menu, then verify the input field.";
const SEARCHING: &str = "Explorer already shows search results. Enter was not sent. Wait for the current search to finish, then inspect the results.";
const NO_PRIVILEGE: &str = "Windows reported 0x80070522 (required privilege missing). The copy did not complete. Do not retry unchanged or request elevation. Cancel the failed copy, then use an authorized writable folder if the task allows it, otherwise report the blocker. Verify the actual file at the destination before extracting.";
const ACCESS_DENIED: &str = "Windows denied access. The file operation did not complete. Do not retry unchanged or request elevation. Use an authorized writable destination if allowed or report the blocker. Verify the destination before continuing.";

pub(super) type Shared = Arc<Mutex<Interaction>>;

const MAX_HISTORY: usize = 8;

#[derive(Default)]
pub(super) struct Interaction {
    previous: Vec<Press>,
    resumed: bool,
    expected: Option<Editor>,
}

#[derive(Clone)]
pub(super) struct Press {
    point: (i32, i32),
    window: Option<WindowIdentity>,
    name: Option<String>,
}

impl Press {
    fn near(&self, p: (i32, i32), bounds: Rect) -> bool {
        let dx = (bounds.width / 32).max(24);
        let dy = (bounds.height / 32).max(18);
        self.point.0.abs_diff(p.0) <= dx && self.point.1.abs_diff(p.1) <= dy
    }

    fn same_control(&self, other: &Self) -> bool {
        self.window.is_some() && self.window == other.window
            && self.name.as_ref().is_some_and(|name| !name.trim().is_empty())
            && self.name == other.name
    }
}

fn control_label(name: &str) -> String {
    let name = name.lines().next().unwrap_or_default().trim().replace('&', "");
    let base = name
        .strip_suffix([')', '）'])
        .and_then(|s| s.rsplit_once(['(', '（']))
        .map_or(name.as_str(), |(text, _)| text);
    base.trim().to_lowercase()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Editor { Rename, Address, Search }

fn editor(kind: FocusKind) -> Option<Editor> {
    match kind {
        FocusKind::ExplorerRename => Some(Editor::Rename),
        FocusKind::ExplorerAddress | FocusKind::ExplorerFolder => Some(Editor::Address),
        FocusKind::ExplorerSearch | FocusKind::Search => Some(Editor::Search),
        _ => None,
    }
}

fn shortcut(chord: &[String]) -> Option<Editor> {
    match chord.join("+").to_ascii_lowercase().as_str() {
        "f2" | "ctrl+shift+n" | "control+shift+n" | "shift+ctrl+n" => Some(Editor::Rename),
        "ctrl+l" | "control+l" | "alt+d" | "f4" => Some(Editor::Address),
        "ctrl+f" | "control+f" | "ctrl+e" | "control+e" | "f3" => Some(Editor::Search),
        _ => None,
    }
}

impl Interaction {
    pub(super) fn resume(&mut self) {
        self.resumed = true;
        self.expected = None;
    }

    fn old_target(&self, point: (i32, i32), bounds: Rect) -> Option<Press> {
        if !self.resumed {
            return None;
        }
        self.previous
            .iter()
            .rev()
            .find(|p| p.near(point, bounds))
            .cloned()
    }

    fn clicked(&mut self, press: Press) {
        self.resumed = false;
        self.expected = match control_label(press.name.as_deref().unwrap_or_default()).as_str() {
            "rename"
            | "đổi tên"
            | "重新命名"
            | "重命名"
            | "folder"
            | "new folder"
            | "thư mục"
            | "thư mục mới"
            | "資料夾"
            | "新增資料夾"
            | "文件夹"
            | "新建文件夹" => Some(Editor::Rename),
            _ => None,
        };
        if self.previous.len() >= MAX_HISTORY {
            self.previous.remove(0);
        }
        self.previous.push(press);
    }

    pub(super) fn key(&mut self, chord: &[String]) {
        if let Some(field) = shortcut(chord) {
            self.expected = Some(field);
        } else if gate::plain_enter(chord) || chord.iter().any(|k| k.eq_ignore_ascii_case("escape") || k.eq_ignore_ascii_case("tab")) {
            self.expected = None;
        }
    }
}

pub(super) fn explorer(frame: &Observation) -> bool {
    frame.active_window.as_ref().and_then(|w| w.app.as_deref())
        .is_some_and(|s| s.eq_ignore_ascii_case("explorer.exe") || s.eq_ignore_ascii_case("explorer"))
}

fn results(window: &WindowInfo) -> bool {
    let title = window.title.to_lowercase();
    [
        "search results",
        "kết quả tìm kiếm",
        "搜索结果",
        "搜尋結果",
        "résultats de recherche",
        "suchergebnisse",
    ]
    .iter()
    .any(|s| title.contains(s))
}

fn pdf(frame: &Observation, point: (i32, i32)) -> bool {
    let Some(window) = &frame.active_window else { return false };
    if window.bounds.is_some_and(|r| !r.contains(point.0, point.1)) { return false }
    let app = window.app.as_deref().unwrap_or_default().to_ascii_lowercase();
    let title = window.title.to_ascii_lowercase();
    let viewer = matches!(
        app.trim_end_matches(".exe"),
        "acrord32" | "acrobat" | "sumatrapdf" | "foxitpdfreader" | "foxitreader" | "pdfxedit" | "nitro_pro"
    );
    viewer
        || (!explorer(frame)
            && title.match_indices(".pdf").any(|(i, _)| {
                title[i + 4..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric())
            }))
}

pub(super) fn copy_error(dialog: &FocusedDialog) -> Option<&'static str> {
    let text = dialog.text.to_lowercase();
    if [
        "0x80070522",
        "a required privilege is not held by the client",
        "privilege is not held",
        "đặc quyền bắt buộc",
        "không có đặc quyền",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        Some(NO_PRIVILEGE)
    } else if [
        "0x80070005",
        "destination folder access denied",
        "folder access denied",
        "file access denied",
        "you need permission to perform this action",
        "provide administrator permission",
        "truy cập bị từ chối",
        "từ chối quyền truy cập",
        "cần quyền quản trị",
        "bạn cần có quyền",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        Some(ACCESS_DENIED)
    } else {
        None
    }
}

fn typed_text(update: &Update) -> Option<&str> {
    match update {
        Update::Ready(Action::Text(s)) => Some(s),
        Update::SemanticAction {intent, target,..} if intent.eq_ignore_ascii_case("clipboard_paste") => Some(target),
        _ => None,
    }
}

fn paste_key(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord }) if matches!(
        chord.join("+").to_ascii_lowercase().as_str(), "ctrl+v" | "control+v" | "shift+insert"))
}

impl Work {
    /// At admission and again at the resolved motor edge. A PDF can contain a
    /// picture of a whole desktop. A label, coordinates or OCR alone do not
    /// establish that anything inside the picture is pressable.
    pub(super) async fn check_document(&self, frame: &Observation, point: (i32, i32)) -> Result<bool, ControlError> {
        if !pdf(frame, point) { return Ok(true); }
        match self.wait(self.desktop.document_control(point)).await {
            Ok(Some(live)) => Ok(live),
            Ok(None) => Ok(!cfg!(windows)),
            Err(ControlError::Desktop(DesktopError::Cancelled)) => Err(DesktopError::Cancelled.into()),
            Err(ControlError::Desktop(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A protected field can never be authorized by these checks. The password
    /// probe and policy are independent and still run on every admitted edit.
    pub(super) async fn guard_keyboard(&self, frame: &Observation, update: &Update) -> Result<Option<&'static str>, ControlError> {
        let text = typed_text(update);
        let paste = paste_key(update) || text == Some("");
        let enter = gate::any_enter(update);
        let erase = gate::erases(update);
        if text.is_none() && !paste && !enter && !gate::plain_space(update) && !erase {
            return Ok(None);
        }
        if self.binding.kind != SurfaceKind::Native {return Ok(None);}
        if !explorer(frame) || self.desktop.run_box(None).is_some() {return Ok(None);}

        let dialog = self.dialog().await?;
        if let Some(open) = &dialog {
            if !open.menu.is_empty() && (text.is_some() || paste) {
                return Ok(Some(MENU));
            }
            if let Some(reason) = copy_error(open)
                && (enter || gate::plain_space(update) || paste)
                && !open.focus.as_deref().is_some_and(gate::cancels)
            {
                return Ok(Some(reason));
            }
            if (text.is_some() || paste) && !open.field && !open.text.is_empty() {
                return Ok(Some(FIELD));
            }
            if !open.menu.is_empty() || !open.text.is_empty() || open.field {
                // A dialog's own edit controls and choices use the dialog rules.
                return Ok(None);
            }
        }
        let kind = match self.wait(self.desktop.focus_kind()).await {
            Ok(k) => k,
            Err(ControlError::Desktop(DesktopError::Cancelled)) => return Err(DesktopError::Cancelled.into()),
            Err(ControlError::Desktop(_)) => FocusKind::Unknown,
            Err(e) => return Err(e),
        };
        let role = editor(kind);
        let expected = self.interaction.lock().unwrap().expected;
        if enter && frame.active_window.as_ref().is_some_and(results)
            && (role == Some(Editor::Search) || matches!(kind, FocusKind::Unknown | FocusKind::Field)) {
            return Ok(Some(SEARCHING));
        }
        if (text.is_some() || paste || enter) && expected.is_some() && expected != role {
            return Ok(Some(FIELD));
        }
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            let valid = match role {
                Some(Editor::Rename) => !text.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']),
                Some(Editor::Address) => folder_path(text),
                Some(Editor::Search) => true,
                None => false,
            };
            if !valid || text.chars().any(char::is_control) {
                return Ok(Some(FIELD));
            }
        } else if paste && role == Some(Editor::Address) {
            // An opaque clipboard could be a command. Pasting a file into
            // the folder list is still an ordinary Explorer operation.
            return Ok(Some(FIELD));
        }
        if (role.is_some() || (paste && kind == FocusKind::Item)) && let Some(attempt) = &self.attempt {
            let _ = attempt.focus.set(kind);
        }
        Ok(None)
    }

    pub(super) async fn check_keyboard_pin(&self) -> Result<(), ControlError> {
        let Some(a) = &self.attempt else { return Ok(()) };
        let Some(&expected) = a.focus.get() else { return Ok(()) };
        let menu_or_dialog = match self.wait(self.desktop.focused_dialog()).await {
            Ok(value) => value.is_some_and(|d| !d.menu.is_empty() || !d.text.is_empty()),
            Err(ControlError::Desktop(DesktopError::Cancelled)) => return Err(DesktopError::Cancelled.into()),
            Err(ControlError::Desktop(_)) => true,
            Err(e) => return Err(e),
        };
        let unchanged = match self.wait(self.desktop.focus_kind()).await {
            Ok(kind) => kind == expected,
            Err(ControlError::Desktop(DesktopError::Cancelled)) => return Err(DesktopError::Cancelled.into()),
            Err(ControlError::Desktop(_)) => false,
            Err(e) => return Err(e),
        };
        if menu_or_dialog || !unchanged {
            return Err(a.refuse(RefusalCode::StaleTarget));
        }
        Ok(())
    }

    /// At admission for explicit point clicks, block PDF illustrations and
    /// blind retries on Explorer copy errors before any confirmation card opens.
    pub(super) async fn guard_click(
        &self,
        frame: &Observation,
        at: (i32, i32),
    ) -> Result<Option<&'static str>, ControlError> {
        if !self.check_document(frame, at).await? {
            return Ok(Some(DOCUMENT));
        }
        if explorer(frame) {
            let dialog = match self.wait(self.desktop.dialog_at(at)).await {
                Ok(dialog) => dialog,
                Err(ControlError::Desktop(DesktopError::Cancelled)) => {
                    return Err(DesktopError::Cancelled.into());
                }
                Err(ControlError::Desktop(_)) => None,
                Err(e) => return Err(e),
            };
            if let Some(error) = dialog.as_ref().and_then(copy_error) {
                let name = match self.wait(self.desktop.label_at(at)).await {
                    Ok(name) => name,
                    Err(ControlError::Desktop(DesktopError::Cancelled)) => {
                        return Err(DesktopError::Cancelled.into());
                    }
                    Err(ControlError::Desktop(_)) => None,
                    Err(e) => return Err(e),
                };
                if !name.as_deref().is_some_and(gate::cancels) {
                    return Ok(Some(error));
                }
            }
        }
        Ok(None)
    }

    // Called after coordinates, semantic nodes, and grounded queries have all
    // resolved to the physical press. No old label is ever sent to the model.
    pub(super) async fn check_interaction(
        &self, frame: &Observation, at: (i32, i32),
    ) -> Result<(), ControlError> {
        let a = self.attempt.as_ref().ok_or(ControlError::Unavailable)?;
        if !self.check_document(frame, at).await? {
            return Err(a.prevent(DOCUMENT));
        }
        let old = self.interaction.lock().unwrap().old_target(at, frame.bounds);
        let folder = explorer(frame);
        let sampled = a.label.get();
        let read = folder || old.is_some();
        let name = if read {
            match self.wait(self.desktop.label_at(at)).await {
                Ok(name) => name,
                Err(ControlError::Desktop(DesktopError::Cancelled)) => return Err(DesktopError::Cancelled.into()),
                Err(ControlError::Desktop(_)) => None,
                Err(e) => return Err(e),
            }
        } else {
            sampled.cloned().flatten()
        };
        let dialog = if folder {
            match self.wait(self.desktop.dialog_at(at)).await {
                Ok(dialog) => dialog,
                Err(ControlError::Desktop(DesktopError::Cancelled)) => return Err(DesktopError::Cancelled.into()),
                Err(ControlError::Desktop(_)) => None,
                Err(e) => return Err(e),
            }
        } else { None };
        if let Some(error) = dialog.as_ref().and_then(copy_error)
            && !name.as_deref().is_some_and(gate::cancels)
        {
            return Err(a.prevent(error));
        }
        if read && sampled.is_some_and(|was| was.is_some() && was != &name) {
            return Err(a.refuse(RefusalCode::StaleTarget));
        }
        if folder || sampled.is_some() || old.is_some() {
            let press = Press { point: at, window: self.desktop.window_identity(frame), name };
            if old.is_some_and(|previous| !previous.same_control(&press)) {
                return Err(a.refuse(RefusalCode::StaleTarget));
            }
            let _ = a.press.set(press);
        }
        Ok(())
    }

    /// A changed region can be an error message. Never report that paste
    /// succeeded merely because the dialog appeared.
    pub(super) async fn file_operation_error(&self, frame: &Observation) -> Option<&'static str> {
        if !explorer(frame) || self.binding.kind != SurfaceKind::Native {return None}
        let a = self.attempt.as_ref()?;
        if a.press
            .get()
            .and_then(|p| p.name.as_deref())
            .is_some_and(gate::cancels)
        {
            return None;
        }
        let potential_copy = match &a.bound.get()?.request().action {
            super::policy::PolicyAction::Native(super::ResolvedStep::Key { chord }) => {
                matches!(
                    chord.join("+").to_ascii_lowercase().as_str(),
                    "ctrl+v" | "control+v" | "shift+insert" | "enter" | "return" | "space"
                )
            }
            super::policy::PolicyAction::Native(
                super::ResolvedStep::Click { .. } | super::ResolvedStep::Drag { .. },
            ) => true,
            _ => false,
        };
        if !potential_copy {return None}
        self.dialog().await.ok().flatten().as_ref().and_then(copy_error)
    }

    pub(super) fn remember_input(&self, frame: &Observation) {
        let Some(a) = self.attempt.as_ref() else {return};
        if let Some(press) = a.press.get() {
            self.interaction.lock().unwrap().clicked(press.clone());
        } else if explorer(frame)
            && let Some(bound) = a.bound.get()
            && let super::policy::PolicyAction::Native(super::ResolvedStep::Key {chord}) = &bound.request().action
        {
            self.interaction.lock().unwrap().key(chord);
        }
    }
}
