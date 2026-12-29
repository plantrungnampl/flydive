//! Destructive proposals are held before any desktop input or native launch.
use super::*;
use crate::desktop::{FocusedDialog, WindowGeometry, WindowIdentity};

impl ControlConfig {
    /// Apply a more restrictive override before handing the configuration to
    /// the owner. No model update or client envelope can change this floor.
    pub fn restrict_execution_mode(&mut self, proposed: ExecutionMode) {
        if proposed.is_stricter_than(self.execution_mode) {
            self.execution_mode = proposed;
        }
    }
}

pub(super) const INEFFECTIVE_REASON: &str =
    "Paused after three actions without screen or focus progress";

#[derive(Default)]
pub(super) struct ProgressGuard {
    ineffective: u8,
    pending: Option<(bool, Observation)>,
}

pub(super) enum ActionProgress {
    Compared(bool),
    AwaitingCapture {
        is_move: bool,
        before: Box<Observation>,
    },
    /// A look or a wait, which sends no input.
    Looked {
        changed: bool,
        waited: Duration,
    },
}

/// How often a model that is stuck may try another way before FlyDive stops.
const MAX_STALLS: u8 = 2;

/// How many times in a row a request got stuck. An action that works resets it.
#[derive(Default)]
pub(super) struct StallGuard {
    stalls: u8,
}

impl StallGuard {
    /// Whether the model may try another way instead of stopping here.
    pub fn retry(&mut self) -> bool {
        let retry = self.stalls < MAX_STALLS;
        self.stalls = self.stalls.saturating_add(1);
        retry
    }
}

impl ProgressGuard {
    pub fn can_defer(&self) -> bool {
        self.ineffective < 2 && self.pending.is_none()
    }

    pub fn awaiting_capture(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns true when this frame settled a deferred action.
    pub fn captured(&mut self, frame: &Observation) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, before)| before.observation_id != frame.observation_id)
            && let Some((is_move, before)) = self.pending.take()
        {
            // Only the first two samples may wait for the next capture.
            self.record(ActionProgress::Compared(progressed_for(
                is_move, &before, frame,
            )));
            return true;
        }
        false
    }

    pub fn observe(&mut self, before: &Observation, after: &Observation) {
        if self.ineffective > 0 && progressed(before, after) {
            self.ineffective = 0;
        }
    }

    pub fn record(&mut self, sample: ActionProgress) -> bool {
        self.record_limit(sample, 3)
    }

    pub fn record_limit(&mut self, sample: ActionProgress, limit: u8) -> bool {
        let progress = match sample {
            ActionProgress::Compared(value) => value,
            ActionProgress::AwaitingCapture { is_move, before } => {
                self.pending = Some((is_move, *before));
                return false;
            }
            // The effect of an earlier action can take a moment to show.
            ActionProgress::Looked { changed, .. } => {
                if changed {
                    self.ineffective = 0;
                }
                return false;
            }
        };
        self.ineffective = if progress {
            0
        } else {
            self.ineffective.saturating_add(1)
        };
        self.ineffective >= limit
    }
}

pub(super) fn progressed_for(is_move: bool, before: &Observation, after: &Observation) -> bool {
    if is_move
        && let (Some(prev), Some(next)) = (before.pointer, after.pointer)
        && (prev.point.x - next.point.x).hypot(prev.point.y - next.point.y) > 1e-3
    {
        return true;
    }
    progressed(before, after)
}

pub(super) fn progressed(before: &Observation, after: &Observation) -> bool {
    use crate::frame::{FrameGate, OsDelta, RoiComparison};
    // FrameGate owns the 256x160 signatures. Check actual pixels as well:
    // a caret can change a bin, and a small edit can vanish in its average.
    let mut frames = FrameGate::default();
    frames.observe(before);
    frames.mark_sent(before.observation_id);
    let delta = frames.observe(after);
    delta.os_delta != OsDelta::default()
        || before.monitors != after.monitors
        || matches!(
            frames.compare_roi(before, after, delta.dirty_rect.unwrap_or(before.bounds)),
            RoiComparison::MeaningfulChange
        )
}

const REPEAT_ACTION_LIMIT: usize = 4;
const REPEAT_CLICK_TOLERANCE: f64 = 0.008 + 1e-9;

#[derive(Default)]
pub(super) struct RepeatGuard {
    last: Option<Update>,
    streak: usize,
}

impl RepeatGuard {
    pub(super) fn blocks(&mut self, update: &Update) -> bool {
        if self
            .last
            .as_ref()
            .is_some_and(|last| identical(last, update))
        {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 1;
        }
        self.last = Some(update.clone());
        self.streak >= REPEAT_ACTION_LIMIT
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

fn identical(a: &Update, b: &Update) -> bool {
    match (a, b) {
        (
            Update::Ready(Action::Click {
                target: Target::Point(a),
                button: a_button,
                count: a_count,
            }),
            Update::Ready(Action::Click {
                target: Target::Point(b),
                button: b_button,
                count: b_count,
            }),
        ) => {
            a_button == b_button
                && a_count == b_count
                && (a.x - b.x).abs() <= REPEAT_CLICK_TOLERANCE
                && (a.y - b.y).abs() <= REPEAT_CLICK_TOLERANCE
        }
        _ => a == b,
    }
}

/// The same operation, even when the model words its expectation differently.
pub(super) fn same_step(a: &Update, b: &Update) -> bool {
    match (a, b) {
        (
            Update::SemanticAction {
                intent: a_intent,
                target: a_target,
                ..
            },
            Update::SemanticAction {
                intent: b_intent,
                target: b_target,
                ..
            },
        ) => a_intent == b_intent && a_target == b_target,
        (Update::Ready(Action::Key { chord: a }), Update::Ready(Action::Key { chord: b })) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
        }
        _ => identical(a, b),
    }
}

/// Local control verbs are never forwarded as remote prompts. Authority for
/// the memory store still comes exclusively from the stamped ingress origin.
pub(super) fn local_command(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    match verb
        .trim_start_matches('/')
        .trim_end_matches(':')
        .to_ascii_lowercase()
        .as_str()
    {
        "remember" | "reset_session" | "resetsession" | "reset-session" | "reset_safety" => true,
        "reset" => words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("session") || s.eq_ignore_ascii_case("safety")),
        "write" | "append" => words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("memory.md")),
        _ => false,
    }
}

pub(super) fn shell(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            matches!(
                word,
                "rm" | "rmdir"
                    | "del"
                    | "erase"
                    | "shred"
                    | "unlink"
                    | "mkfs"
                    | "dd"
                    | "wipefs"
                    | "truncate"
                    | "chmod"
                    | "chown"
                    | "chgrp"
                    | "setfacl"
                    | "remove-item"
                    | "diskpart"
                    | "icacls"
                    | "revoke"
                    | "grant"
            )
        })
}

const VIETNAMESE_RISKS: &[&str] = &[
    "xóa",
    "xoá",
    "gỡ",
    "loại bỏ",
    "thùng rác",
    "đổ rác",
    "dọn sạch",
    "làm trống",
    "gửi",
    "gởi",
    "nộp",
    "thanh toán",
    "trả tiền",
    "chuyển tiền",
    "chuyển khoản",
    "mua",
    "đặt hàng",
    "xác nhận",
    "cho phép",
    "cấp quyền",
    "phân quyền",
    "quyền truy cập",
    "quyền hạn",
    "quyền ứng dụng",
    "ủy quyền",
    "uỷ quyền",
    "thu hồi",
    "duyệt",
    "chấp thuận",
    "xuất bản",
    "đăng",
    "ghi đè",
    "thực thi",
];

/// Everyday compounds that contain a one-syllable risk, such as "trình duyệt"
/// (browser) around "duyệt" (approve).
const VIETNAMESE_HARMLESS: &[&str] = &[
    "trình duyệt",
    "kiểm duyệt",
    "duyệt web",
    "duyệt tệp",
    "đã duyệt",
    "chờ duyệt",
    "đợi duyệt",
    "gỡ lỗi",
    "gỡ rối",
    "đăng nhập",
    "đăng xuất",
    "đăng ký",
    "đăng kí",
    "bài đăng",
    "người đăng",
    "ngày đăng",
    "đã đăng",
    "đã gửi",
    "người gửi",
    "kính gửi",
    "tiền gửi",
    "đã gởi",
    "người gởi",
    "kính gởi",
    "người mua",
    "đã mua",
    "mua sắm",
];

/// Vietnamese words often span syllables, so whole phrases are matched in order.
/// A harmless compound cancels only a one-syllable risk at the same place.
pub(crate) fn vietnamese_risk(text: &str, extra: &[&str]) -> bool {
    let text = text.to_lowercase();
    let words = text
        .split(|c: char| !c.is_alphanumeric() || matches!(c, '\u{3400}'..='\u{9fff}'))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let spans = |phrases: &[&str]| {
        let mut found = Vec::new();
        for phrase in phrases {
            let phrase = phrase.split(' ').collect::<Vec<_>>();
            for start in 0..words.len() {
                if words[start..].starts_with(&phrase) {
                    found.push(start..start + phrase.len());
                }
            }
        }
        found
    };
    let harmless = spans(VIETNAMESE_HARMLESS);
    spans(VIETNAMESE_RISKS)
        .into_iter()
        .chain(spans(extra))
        .any(|risk| risk.len() > 1 || !harmless.iter().any(|span| span.contains(&risk.start)))
}

/// Discarding a draft or changes, also by closing without saving them. "Hủy",
/// "Hủy bỏ" and "取消" alone mean Cancel.
const DISCARDS: &[&str] = &[
    "discard",
    "discarded",
    "hủy thư nháp",
    "huỷ thư nháp",
    "hủy bản nháp",
    "huỷ bản nháp",
    "bỏ thư nháp",
    "bỏ bản nháp",
    "don t save",
    "dont save",
    "do not save",
    "without saving",
    "không lưu",
];
const CHINESE_DISCARDS: &[&str] = &[
    "放弃",
    "放棄",
    "丢弃",
    "丟棄",
    "舍弃",
    "捨棄",
    "不保存",
    "不儲存",
];

/// Lowercase words, each with a space on both sides.
fn spaced(text: &str) -> String {
    let text = text.to_lowercase();
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    format!(" {} ", words.join(" "))
}

fn has_phrase(spaced: &str, phrases: &[&str]) -> bool {
    phrases
        .iter()
        .any(|phrase| spaced.contains(&format!(" {phrase} ")))
}

fn discards(text: &str) -> bool {
    // "&" underlines a letter, also inside a word.
    let text = &text.replace('&', "");
    CHINESE_DISCARDS.iter().any(|word| text.contains(word)) || has_phrase(&spaced(text), DISCARDS)
}

/// A dialog that asks whether to save before something closes.
fn asks_to_save(text: &str) -> bool {
    [
        "保存更改",
        "是否保存",
        "要保存",
        "儲存變更",
        "是否儲存",
        "要儲存",
    ]
    .iter()
    .any(|word| text.contains(word))
        || has_phrase(
            &spaced(text),
            &[
                "save changes",
                "save your changes",
                "save the changes",
                "save your work",
                "want to save",
                "lưu thay đổi",
                "lưu các thay đổi",
                "lưu những thay đổi",
                "muốn lưu",
            ],
        )
}

/// A button that says no. In a dialog that asks whether to save, it throws the
/// work away.
fn declines(label: &str) -> bool {
    label.lines().any(|line| {
        let line = line.replace('&', "");
        let name = spaced(line.split(['(', '（']).next().unwrap_or_default());
        matches!(
            name.trim(),
            "no" | "no to all" | "không" | "khong" | "否" | "いいえ" | "nein" | "non" | "нет"
        )
    })
}

/// Cancel backs out. No can discard work in a save prompt.
pub(super) fn cancels(label: &str) -> bool {
    let name = label
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .replace('&', "");
    let button = name
        .strip_suffix([')', '）'])
        .and_then(|s| s.rsplit_once(['(', '（']))
        .filter(|(_, key)| key.chars().count() == 1)
        .map_or(name.as_str(), |(text, _)| text);
    matches!(
        spaced(button).trim(),
        "cancel"
            | "hủy"
            | "huỷ"
            | "hủy bỏ"
            | "huỷ bỏ"
            | "取消"
            | "キャンセル"
            | "annuler"
            | "отмена"
            | "abbrechen"
            | "cancelar"
    )
}

/// A name that says nothing, such as "Button1" or an icon.
fn unclear(label: &str) -> bool {
    let name = label.lines().next().unwrap_or_default().trim();
    let word = name.trim_end_matches(|c: char| c.is_ascii_digit());
    !name.chars().any(char::is_alphanumeric)
        || (word != name && word.trim_end().chars().all(char::is_alphabetic))
}

/// Custom affirmative labels need the question too. Only a definite refusal
/// is safe in a loss prompt, and refusing to save can itself discard work.
pub(super) fn answer_loses(label: &str, dialog: &FocusedDialog) -> bool {
    if cancels(label) {
        return false;
    }
    if declines(label) {
        return asks_to_save(&dialog.text);
    }
    if !dialog.menu.is_empty() && dialog.text.trim().is_empty() {
        return unclear(label) && dialog.menu.iter().any(risky_item);
    }
    loses(&dialog.text)
        || (unclear(label) && at_risk(dialog))
        || (dialog.text.trim().is_empty() && (accepts(label) || unclear(label)))
}

/// A control that turns the computer off or ends the session of the user, which
/// closes everything.
fn ends_session(name: &str) -> bool {
    let name = name.trim();
    let name = [
        "update and ",
        "cập nhật và ",
        "更新并",
        "更新並",
        "更新して",
        "업데이트 및 ",
        "actualizar y ",
        "atualizar e ",
        "обновить и ",
        "aktualisieren und ",
    ]
    .iter()
    .find_map(|update| name.strip_prefix(update))
    .unwrap_or(name);
    matches!(
        name,
        "shut down"
            | "shutdown"
            | "power off"
            | "turn off"
            | "restart"
            | "restart now"
            | "reboot"
            | "sign out"
            | "log out"
            | "log off"
            | "tắt máy"
            | "khởi động lại"
            | "đăng xuất"
            | "关机"
            | "關機"
            | "重启"
            | "重新啟動"
            | "注销"
            | "登出"
            | "シャットダウン"
            | "再起動"
            | "サインアウト"
            | "시스템 종료"
            | "다시 시작"
            | "로그아웃"
            | "apagar"
            | "reiniciar"
            | "cerrar sesión"
            | "desligar"
            | "sair"
            | "завершение работы"
            | "завершить работу"
            | "перезагрузка"
            | "перезагрузить"
            | "выход"
            | "herunterfahren"
            | "neu starten"
            | "abmelden"
    )
}

/// A control that closes a tab or a window, or ends the whole session, by its
/// own name or because the platform says so. Anything longer that only
/// mentions it, such as a search result, starts with another word.
pub(super) fn closes(label: &str) -> bool {
    const CLOSE: &[&str] = &[
        "close",
        "đóng",
        "cerrar",
        "fechar",
        "закрыть",
        "schließen",
        "fermer",
    ];
    const WHAT: &[&str] = &[
        "tab",
        "tabs",
        "window",
        "windows",
        "all",
        "others",
        "group",
        "thẻ",
        "cửa sổ",
        "tất cả",
        "nhóm",
        "pestaña",
        "pestañas",
        "ventana",
        "ventanas",
        "guia",
        "guias",
        "janela",
        "janelas",
        "вкладку",
        "вкладки",
        "окно",
        "окна",
        "fenster",
        "onglet",
        "onglets",
        "fenêtre",
    ];
    label.lines().any(|line| {
        let name = spaced(&line.replace('&', ""));
        let words = name.split_whitespace().collect::<Vec<_>>();
        // German puts the verb last.
        let verb = [words.first(), words.last()]
            .into_iter()
            .flatten()
            .any(|word| CLOSE.contains(word));
        (verb && has_phrase(&name, WHAT))
            || matches!(name.trim(), "exit" | "quit" | "thoát")
            || ends_session(&name)
            || (["关闭", "關閉", "閉じる", "닫기"]
                .iter()
                .any(|word| line.contains(word))
                && [
                    "标签",
                    "標籤",
                    "分頁",
                    "分页",
                    "窗口",
                    "視窗",
                    "全部",
                    "所有",
                    "其他",
                    "タブ",
                    "ウィンドウ",
                    "탭",
                    "창",
                ]
                .iter()
                .any(|word| line.contains(word)))
    })
}

/// The point is on a switch of Windows Settings.
pub(super) fn changes_setting(label: &str) -> bool {
    label
        .lines()
        .any(|line| line == crate::desktop::LABEL_SETTING)
}

/// The point is on a tab, which the platform says in a line of its own.
pub(super) fn on_tab(label: &str) -> bool {
    label.lines().any(|line| line == crate::desktop::LABEL_TAB)
}

/// A dialog that says this asks whether to delete or discard something.
fn loses(text: &str) -> bool {
    // "Save your changes, or they will be lost?" loses nothing with Yes.
    let unsaved = !asks_to_save(text)
        && (["未儲存", "未保存"].iter().any(|word| text.contains(word))
            || has_phrase(
                &spaced(text),
                &[
                    "unsaved changes",
                    "changes will be lost",
                    "without saving",
                    "thay đổi chưa lưu",
                    "chưa được lưu",
                    "sẽ bị mất",
                    "không lưu",
                ],
            ));
    unsaved
        || discards(text)
        || [
            "删除",
            "刪除",
            "移除",
            "清空",
            "覆盖",
            "覆蓋",
            "取代",
            "削除",
            "上書き",
            "삭제",
        ]
        .iter()
        .any(|word| text.contains(word))
        || has_phrase(
            &spaced(text),
            &[
                "delete",
                "deleted",
                "erase",
                "erased",
                "remove",
                "removed",
                "xóa",
                "xoá",
                "loại bỏ",
                "overwrite",
                "overwritten",
                "replace",
                "already exists",
                "already contains a file",
                "empty the recycle bin",
                "empty trash",
                "xoa",
                "ghi đè",
                "ghi de",
                "thay thế",
                "thay the tep",
                "đã tồn tại",
                "da ton tai",
                "làm trống thùng rác",
                "dọn sạch thùng rác",
                "löschen",
                "supprimer",
                "eliminar",
                "удалить",
            ],
        )
}

/// The dialog asks about something that can get lost.
pub(super) fn at_risk(dialog: &FocusedDialog) -> bool {
    loses(&dialog.text) || asks_to_save(&dialog.text) || dialog.menu.iter().any(risky_item)
}

/// A button that says yes to whatever its dialog asks, such as "Yes", "&Có" or
/// "是(Y)". On its own it says nothing about the risk.
pub(super) fn accepts(label: &str) -> bool {
    label.lines().any(|line| {
        let line = line.replace('&', "");
        let name = spaced(line.split(['(', '（']).next().unwrap_or_default());
        matches!(
            name.trim(),
            "yes"
                | "yes to all"
                | "replace"
                | "replace all"
                | "thay thế"
                | "thay the"
                | "ok"
                | "okay"
                | "continue"
                | "proceed"
                | "confirm"
                | "có"
                | "vâng"
                | "co"
                | "vang"
                | "đúng"
                | "dong y"
                | "tiếp"
                | "はい"
                | "예"
                | "ja"
                | "oui"
                | "sí"
                | "да"
                | "đồng ý"
                | "tiếp tục"
                | "xác nhận"
                | "是"
                | "好"
                | "确定"
                | "確定"
                | "继续"
                | "繼續"
        )
    })
}

/// The name in a click on a described control, whose place is not known yet.
pub(super) fn clicked_name(update: &Update) -> Option<&str> {
    match update {
        Update::Ready(Action::Click {
            target: Target::Query(label),
            ..
        }) => Some(label),
        Update::SemanticAction { intent, target, .. } if intent.eq_ignore_ascii_case("click") => {
            Some(target)
        }
        _ => None,
    }
}

/// The characters this would type, and whether Alt is held with them.
pub(super) fn typed(update: &Update) -> Option<(&str, bool)> {
    match update {
        Update::Ready(Action::Text(text)) => Some((text, false)),
        Update::Ready(Action::Key { chord }) => {
            let (key, modifiers) = chord.split_last()?;
            let alt = modifiers.iter().any(|key| key.eq_ignore_ascii_case("alt"));
            let plain = modifiers
                .iter()
                .all(|key| key.eq_ignore_ascii_case("alt") || key.eq_ignore_ascii_case("shift"));
            let key = if key.eq_ignore_ascii_case("space") {
                " "
            } else {
                key
            };
            (plain && printable(key)).then_some((key, alt))
        }
        _ => None,
    }
}

/// A menu item that loses something, or that cannot be read.
pub(super) fn risky_item(item: &crate::desktop::MenuItem) -> bool {
    item.name.is_empty() || destructive(&item.name) || closes(&item.name)
}

/// The risky menu item that this key chooses, for the card: "Press u" does not
/// say what the user is asked to approve.
pub(super) fn chosen_item<'a>(update: &Update, dialog: &'a FocusedDialog) -> Option<&'a str> {
    let Update::Ready(Action::Key { .. }) = update else {
        return None;
    };
    let key = typed(update)?.0.chars().flat_map(char::to_lowercase).next();
    dialog
        .menu
        .iter()
        .find(|item| item.key.is_some() && item.key == key && risky_item(item))
        .map(|item| item.name.as_str())
        .filter(|name| !name.is_empty())
}

/// A letter chooses a menu item by its access key. After more than one, a
/// submenu can be open that nobody has looked at.
fn menu_accepts(text: &str, menu: &[crate::desktop::MenuItem]) -> bool {
    let mut chars = text.chars().flat_map(char::to_lowercase);
    let first = chars.next();
    chars.next().is_some()
        || menu.iter().any(|item| {
            risky_item(item) && (first == Some(' ') || item.key.is_none() || item.key == first)
        })
}

/// In a dialog, Space presses the focused button and a letter the button that
/// it is underlined in. "n" says no, which loses something only where the
/// question is whether to save.
pub(super) fn typing_accepts(update: &Update, dialog: &FocusedDialog) -> bool {
    let Some((text, alt)) = typed(update) else {
        return false;
    };
    if !dialog.menu.is_empty() {
        return menu_accepts(text, &dialog.menu);
    }
    if dialog.field && !alt {
        return false;
    }
    let (loss, save) = (loses(&dialog.text), asks_to_save(&dialog.text));
    text.chars().any(|c| match c {
        ' ' => dialog.focus.as_deref().map_or(loss, |focus| {
            (loss && focus.is_empty())
                || answer_loses(focus, dialog)
                || ((loss || save) && destructive(focus))
        }),
        'n' | 'N' => save,
        c => loss && c.is_alphanumeric(),
    })
}

pub(super) fn destructive(label: &str) -> bool {
    // These labels are often embedded in unsegmented button text.
    if [
        "删除", "刪除", "移除", "清空", "支付", "付款", "转账", "轉帳", "发送", "發送", "确认",
        "確認", "提交", "覆盖", "覆蓋", "购买", "購買", "授权", "授權", "削除", "送信", "支払",
        "購入", "삭제", "전송", "결제",
    ]
    .iter()
    .any(|word| label.contains(word))
        || vietnamese_risk(label, &[])
        || has_phrase(
            &spaced(label),
            &[
                "overwrite",
                "replace file",
                "replace the file",
                "don t save",
                "không lưu",
                "ghi de",
            ],
        )
        || discards(label)
    {
        return true;
    }
    label
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() || matches!(c, '\u{3400}'..='\u{9fff}'))
        .any(|word| {
            matches!(
                word,
                "delete"
                    | "eliminar"
                    | "borrar"
                    | "enviar"
                    | "pagar"
                    | "comprar"
                    | "supprimer"
                    | "effacer"
                    | "envoyer"
                    | "payer"
                    | "acheter"
                    | "löschen"
                    | "senden"
                    | "bezahlen"
                    | "kaufen"
                    | "excluir"
                    | "apagar"
                    | "удалить"
                    | "отправить"
                    | "оплатить"
                    | "очистить"
                    | "купить"
                    | "подтвердить"
                    | "разрешить"
                    | "перевести"
                    | "опубликовать"
                    | "перезаписать"
                    | "remove"
                    | "trash"
                    | "erase"
                    | "send"
                    | "submit"
                    | "purchase"
                    | "buy"
                    | "pay"
                    | "checkout"
                    | "publish"
                    | "grant"
                    | "revoke"
                    | "permissions"
                    | "permission"
                    | "approve"
                    | "allow"
                    | "filedelete"
                    | "externalsend"
                    | "terminalexec"
                    | "exec"
                    | "execute"
                    | "install"
                    | "uninstall"
                    | "overwrite"
            )
        })
        // Everyday words, so only as the whole name.
        || label.lines().any(|line| {
            matches!(
                spaced(line).trim(),
                "post" | "tweet" | "comment" | "reply" | "order" | "bình luận"
            )
        })
        || has_phrase(
            &spaced(label),
            &["place order", "place your order", "order now"],
        )
}

/// Pressing a focused control with this name does something risky. A list row
/// can hold a whole message, so only a short name counts as a label.
pub(crate) fn risky_press(name: &str, row: bool) -> bool {
    const LABEL_CHARS: usize = 60;
    closes(name)
        || runs_file(name)
        || (!(row && name.chars().count() > LABEL_CHARS) && destructive(name))
}

/// The name says what the control does. "Yes" and "No" need their question.
pub(crate) fn routine_press(name: &str) -> bool {
    !name.trim().is_empty() && !accepts(name) && !declines(name)
}

/// An overlay can leave the old semantic node intact. A different button
/// that can confirm a dialog or perform a risky action invalidates the aim.
/// Ignore accelerator markers and the metadata lines appended by Windows.
pub(super) fn conflicting_hit(expected: Option<&str>, label: &str) -> bool {
    let hit = label.lines().next().unwrap_or_default().trim();
    if hit.is_empty() || (routine_press(hit) && !risky_press(hit, false)) {
        return false;
    }
    let name = expected.and_then(|s| s.lines().next()).unwrap_or_default();
    spaced(&hit.replace('&', "")) != spaced(&name.replace('&', ""))
}

/// The name of a program that installs something, or of a script.
fn runs_file(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    let mut words = name.split_whitespace();
    let single = words.next().is_some() && words.next().is_none();
    (single && installs(&name))
        || [
            ".exe", ".msi", ".msix", ".bat", ".cmd", ".ps1", ".vbs", ".reg",
        ]
        .iter()
        .any(|kind| name.ends_with(kind))
}

/// Whether the Run box only opens something known and harmless with this. A
/// shell, a script, any other argument and an unknown program are not that.
fn opens_a_tool(command: &str) -> bool {
    use crate::desktop::win32_plan::{AppTarget, app_target};
    const PROGRAMS: [&str; 13] = [
        "calc",
        "charmap",
        "control",
        "dxdiag",
        "explorer",
        "msinfo32",
        "mspaint",
        "notepad",
        "perfmon",
        "resmon",
        "snippingtool",
        "taskmgr",
        "winver",
    ];
    const PANELS: [&str; 20] = [
        "appwiz.cpl",
        "control folders",
        "control fonts",
        "control printers",
        "desk.cpl",
        "devmgmt.msc",
        "diskmgmt.msc",
        "eventvwr.msc",
        "firewall.cpl",
        "inetcpl.cpl",
        "intl.cpl",
        "main.cpl",
        "mmsys.cpl",
        "ncpa.cpl",
        "powercfg.cpl",
        "printmanagement.msc",
        "services.msc",
        "sysdm.cpl",
        "taskschd.msc",
        "timedate.cpl",
    ];
    let command = command.trim().to_ascii_lowercase();
    PANELS.contains(&command.as_str())
        || PROGRAMS.contains(&command.strip_suffix(".exe").unwrap_or(&command))
        || (command.starts_with("ms-settings:")
            && matches!(app_target(&command), Ok(AppTarget::Settings(_))))
}

/// Whether this step can run what the Run box holds without a card. Enter with
/// a modifier can run it as administrator, and typed letters change it first.
pub(super) fn routine_run(update: &Update, command: &str) -> bool {
    let presses = match update {
        Update::Ready(Action::Key { chord }) => plain_enter(chord) || plain_space(update),
        Update::Ready(Action::Click { .. }) => true,
        Update::SemanticAction { intent, .. } => intent.eq_ignore_ascii_case("click"),
        _ => false,
    };
    presses && opens_a_tool(command)
}

/// Enter with any modifier.
pub(super) fn any_enter(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord })
        if chord.last().is_some_and(|key| plain_enter(std::slice::from_ref(key))))
}

/// Space alone, which presses the focused control.
pub(super) fn plain_space(update: &Update) -> bool {
    match update {
        Update::Ready(Action::Key { chord }) => {
            matches!(chord.as_slice(), [key] if key == " " || key.eq_ignore_ascii_case("space"))
        }
        Update::Ready(Action::Text(text)) => text == " ",
        _ => false,
    }
}

/// Text for a search box that ends with its only line break and is no command.
/// After an earlier break the rest would land somewhere else.
pub(super) fn searches_once(update: &Update) -> bool {
    let text = match update {
        Update::Ready(Action::Text(text)) => text,
        Update::SemanticAction { target, .. } => target,
        _ => return false,
    };
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix(['\r', '\n']))
        .unwrap_or(text);
    !breaks_lines(line) && !runs_command(line)
}

/// The name of a field starts by saying that it searches.
pub(crate) fn names_a_search(name: &str) -> bool {
    let name = spaced(name);
    [
        "search",
        "tìm",
        "tra cứu",
        "buscar",
        "rechercher",
        "suchen",
        "поиск",
    ]
    .iter()
    .any(|word| name.starts_with(&format!(" {word} ")))
        || ["搜索", "搜尋", "検索", "검색"]
            .iter()
            .any(|word| name.trim_start().starts_with(word))
}

/// Text that the Start menu could run as a command.
pub(crate) fn runs_command(text: &str) -> bool {
    let web = ["http://", "https://"]
        .iter()
        .any(|scheme| text.trim_start().starts_with(scheme));
    text.contains('\\')
        || text.contains(" /")
        || text.contains(" -")
        || (!web && text.contains(":/"))
        || closes(text)
        || runs_file(text)
        || shell(text)
        || spaced(text)
            .split_whitespace()
            .any(|word| matches!(word, "shutdown" | "logoff" | "format" | "reset"))
}

/// An address whose words, apart from what is searched for, name a risk.
fn risky_url(target: &str) -> bool {
    const QUERIES: [&str; 7] = ["q", "query", "search", "search_query", "keyword", "k", "wd"];
    let Ok(url) = url::Url::parse(target) else {
        return destructive(target);
    };
    destructive(url.host_str().unwrap_or_default())
        || destructive(url.path())
        || destructive(url.fragment().unwrap_or_default())
        || url.query_pairs().any(|(key, value)| {
            !QUERIES.contains(&&*key) && (destructive(&key) || destructive(&value))
        })
}

/// Starting this program installs or removes software.
pub(super) fn installs(app: &str) -> bool {
    let app = app.to_lowercase();
    ["setup", "install", "unins"]
        .iter()
        .any(|word| app.contains(word))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    ReadOnly,
    DesktopInput,
    ExternalInput,
    StillExport,
}

impl Effect {
    pub const fn requires_execution_authority(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub const fn requires_target_preflight(self) -> bool {
        self.is_actuation()
    }

    pub const fn is_actuation(self) -> bool {
        matches!(self, Self::DesktopInput | Self::ExternalInput)
    }
}

pub(super) fn effect(update: &Update) -> Effect {
    match update {
        Update::StillExport => Effect::StillExport,
        Update::SemanticAction { .. } | Update::Block(_) => Effect::DesktopInput,
        Update::Ready(action) => match action {
            Action::Move { .. }
            | Action::Click { .. }
            | Action::Drag { .. }
            | Action::Scroll { .. }
            | Action::Key { .. }
            | Action::Text(_) => Effect::DesktopInput,
            Action::Inspect { .. }
            | Action::Wait(_)
            | Action::Stop
            | Action::Circle { .. }
            | Action::Box { .. }
            | Action::Arrow { .. }
            | Action::Label { .. }
            | Action::Clear => Effect::ReadOnly,
        },
        Update::Begin(_)
        | Update::Delta(_)
        | Update::Cancelled(_)
        | Update::SceneDelta { .. }
        | Update::TaskList(_) => Effect::ReadOnly,
    }
}

/// Delete or Backspace, alone or with one of Ctrl and Shift. In text it only
/// takes away text. Ctrl+Shift+Delete clears the data of a browser.
pub(super) fn erases(update: &Update) -> bool {
    let Update::Ready(Action::Key { chord }) = update else {
        return false;
    };
    let is = |key: &str, names: &[&str]| names.iter().any(|name| key.eq_ignore_ascii_case(name));
    match chord.as_slice() {
        [key] => is(key, &["delete", "del", "backspace"]),
        [modifier, key] => {
            is(modifier, &["ctrl", "control", "shift"]) && is(key, &["delete", "del", "backspace"])
        }
        _ => false,
    }
}

/// Text with line breaks, each of which presses Enter, and no other control key.
pub(super) fn typed_lines(update: &Update) -> bool {
    match update {
        Update::Ready(Action::Text(text)) => breaks_lines(text),
        Update::SemanticAction { intent, target, .. } => {
            intent.eq_ignore_ascii_case("clipboard_paste") && breaks_lines(target)
        }
        _ => false,
    }
}

fn breaks_lines(text: &str) -> bool {
    text.contains(['\r', '\n']) && !text.contains(['\x08', '\x7f'])
}

pub(super) fn single_backspace(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord }) if matches!(chord.as_slice(), [key] if key.eq_ignore_ascii_case("backspace")))
}

/// Enter alone. With a modifier it can mean "send" outside a text field too.
pub(super) fn plain_enter(chord: &[String]) -> bool {
    matches!(chord, [key]
        if matches!(key.to_ascii_lowercase().as_str(), "enter" | "return" | "kp_enter"))
}

fn printable(key: &str) -> bool {
    key.eq_ignore_ascii_case("space")
        || (key.chars().count() == 1 && !key.starts_with(char::is_control))
}

fn command_modifier(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "cmd" | "command" | "meta" | "super" | "win"
    )
}

pub(super) fn protected_entry(update: &Update) -> bool {
    match update {
        Update::Ready(Action::Text(_)) => true,
        Update::SemanticAction { intent, .. } => intent.eq_ignore_ascii_case("clipboard_paste"),
        Update::Ready(Action::Key { chord }) => {
            let command = chord
                .iter()
                .position(|key| command_modifier(key))
                .unwrap_or(chord.len());
            (chord.iter().any(|k| k.eq_ignore_ascii_case("shift"))
                && chord.iter().any(|k| k.eq_ignore_ascii_case("insert")))
                || chord[..command].iter().any(|key| printable(key))
                || chord[command..]
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case("v"))
        }
        _ => false,
    }
}

pub(super) fn editable(observation: &Observation) -> bool {
    observation
        .active_window
        .as_ref()
        .and_then(|window| window.editable)
        == Some(true)
}

fn has_control_key(text: &str) -> bool {
    text.contains(['\r', '\n', '\x08', '\x7f'])
}

pub(super) fn requires_review(update: &Update) -> bool {
    match update {
        Update::Ready(Action::Key { chord }) => {
            let chord = chord.join("+").to_ascii_lowercase();
            let keys = chord
                .split(['+', ' '])
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            let command = keys.iter().any(|key| {
                matches!(
                    *key,
                    "ctrl" | "control" | "cmd" | "meta" | "command" | "super" | "win"
                )
            });
            keys.iter().any(|key| {
                matches!(
                    *key,
                    "delete" | "del" | "backspace" | "enter" | "return" | "kp_enter"
                ) || (command && matches!(*key, "w" | "q" | "f4"))
                    || (keys.contains(&"alt") && *key == "f4")
            })
        }
        // Words are only text until Enter runs or sends them.
        Update::Ready(Action::Text(text)) => has_control_key(text),
        Update::Ready(
            Action::Click {
                target: Target::Query(label),
                ..
            }
            | Action::Drag {
                to: Target::Query(label),
                ..
            },
        ) => destructive(label) || closes(label),
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => match intent.to_ascii_lowercase().as_str() {
            // What these do is known, whatever the model expects of them.
            // Closing a window has a rule of its own.
            "focus_window" | "close_window" => false,
            "launch_app" => shell(target) || installs(target),
            "open_url" => risky_url(target),
            "clipboard_paste" => has_control_key(target),
            _ => {
                destructive(intent)
                    || shell(intent)
                    || shell(target)
                    || destructive(target)
                    || destructive(expected_effect)
                    || (intent.eq_ignore_ascii_case("click") && closes(target))
            }
        },
        Update::Block(block) => block
            .steps()
            .iter()
            .any(|step| requires_review(&Update::Ready(step.clone().into()))),
        _ => false,
    }
}

/// The part of requires_review that fits the step, as a fixed name for the log.
pub(super) fn review_rule(update: &Update) -> &'static str {
    match update {
        Update::Ready(Action::Key { .. }) => "key",
        Update::Ready(Action::Text(_)) => "text_control_key",
        Update::Block(_) => "block",
        _ => "risky_word",
    }
}

pub(super) fn summary(update: &Update) -> String {
    let detail = match update {
        Update::Block(block) => format!("Run {} steps", block.steps().len()),
        Update::Ready(Action::Key { chord }) => chord.join("+"),
        Update::Ready(Action::Wait(delay)) => format!("Wait {} ms", delay.as_millis()),
        Update::Ready(Action::Text(text)) => format!("Type {text}"),
        Update::Ready(Action::Click {
            target: Target::Query(label),
            ..
        }) => format!("Click {label}"),
        Update::Ready(Action::Drag {
            to: Target::Query(label),
            ..
        }) => format!("Drag to {label}"),
        Update::SemanticAction {
            expected_effect, ..
        } if destructive(expected_effect) => expected_effect.clone(),
        Update::SemanticAction { intent, target, .. } => format!("{intent} {target}"),
        _ => crate::ui_copy::STATUS_REVIEWING.to_owned(),
    };
    detail.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn details(
    update: &Update,
    application: Option<String>,
) -> Arc<crate::overlay::ReviewDetails> {
    use crate::overlay::{ReviewAction, ReviewDetails};
    if application.is_some() && protected_entry(update) {
        // Show the operation and its extent without echoing private input.
        let action = match update {
            Update::Ready(Action::Text(text)) => ReviewAction::Text {
                characters: text.chars().count(),
            },
            Update::SemanticAction { target, .. } => ReviewAction::Paste {
                characters: (!target.is_empty()).then(|| target.chars().count()),
            },
            Update::Ready(Action::Key { chord }) if chord.iter().all(|key| printable(key)) => {
                ReviewAction::Text {
                    characters: chord.len(),
                }
            }
            Update::Ready(Action::Key { chord }) => {
                let mut chord = chord.clone();
                for key in chord.iter_mut().take_while(|key| !command_modifier(key)) {
                    if printable(key) {
                        *key = "*".into();
                    }
                }
                ReviewAction::Key { chord }
            }
            _ => unreachable!("only protected entry can have an unknown focus"),
        };
        return Arc::new(ReviewDetails {
            action,
            target: None,
            application,
            display: None,
            effect: None,
            again: false,
        });
    }
    let target_text = |t: &Target| match t {
        Target::Node(id) => Some(format!("#{id}")),
        Target::Query(q) => Some(q.trim().to_owned()).filter(|s| !s.is_empty()),
        Target::Point(p) => Some(format!("{:.0}%, {:.0}%", p.x * 100., p.y * 100.)),
    };
    let d = match update {
        Update::StillExport => ReviewDetails {
            action: ReviewAction::StillExport,
            target: None,
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Block(block) => ReviewDetails {
            action: ReviewAction::Block {
                steps: block.steps().len(),
            },
            target: None,
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Move { target }) => ReviewDetails {
            action: ReviewAction::Move,
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Click {
            target,
            button,
            count,
        }) => ReviewDetails {
            action: ReviewAction::Click {
                button: *button,
                count: *count,
            },
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Drag { from, to, via }) => ReviewDetails {
            action: ReviewAction::Drag,
            target: target_text(from).zip(target_text(to)).map(|(a, b)| {
                let way = if via.is_empty() { "" } else { " -> ..." };
                format!("{a}{way} -> {b}")
            }),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Scroll { target, delta }) => ReviewDetails {
            action: ReviewAction::Scroll { delta: *delta },
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Key { chord }) => ReviewDetails {
            action: ReviewAction::Key {
                chord: chord.clone(),
            },
            target: None,
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Text(text)) => ReviewDetails {
            action: ReviewAction::Text {
                characters: text.chars().count(),
            },
            target: Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty()),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::Ready(Action::Wait(delay)) => ReviewDetails {
            action: ReviewAction::Wait {
                ms: delay.as_millis() as u64,
            },
            target: None,
            application: None,
            display: None,
            effect: None,
            again: false,
        },
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => {
            let action = match intent.to_ascii_lowercase().as_str() {
                "clipboard_paste" | "paste" => ReviewAction::Paste { characters: None },
                "launch_app" | "launch" => ReviewAction::LaunchApp,
                "open_url" => ReviewAction::OpenUrl,
                "focus_window" | "focus" => ReviewAction::FocusWindow,
                "close_window" => ReviewAction::CloseWindow,
                _ => ReviewAction::Click {
                    button: crate::desktop::MouseButton::Left,
                    count: 1,
                },
            };
            ReviewDetails {
                application: if matches!(
                    action,
                    ReviewAction::LaunchApp | ReviewAction::CloseWindow
                ) {
                    application
                } else {
                    None
                },
                action,
                target: Some(target.trim().to_owned()).filter(|s| !s.is_empty()),
                display: None,
                effect: Some(expected_effect.trim().to_owned()).filter(|s| !s.is_empty()),
                again: false,
            }
        }
        _ => ReviewDetails {
            action: ReviewAction::Click {
                button: crate::desktop::MouseButton::Left,
                count: 1,
            },
            target: Some(summary(update)),
            application: None,
            display: None,
            effect: None,
            again: false,
        },
    };
    std::sync::Arc::new(d)
}

pub(super) fn on_display(
    action: &ResolvedAction,
    monitors: &[crate::desktop::MonitorInfo],
) -> bool {
    let inside = |(x, y)| {
        action.bounds.contains(x, y)
            && (monitors.is_empty() || monitors.iter().any(|m| m.bounds.contains(x, y)))
    };
    match &action.step {
        ResolvedStep::Click { target, .. }
        | ResolvedStep::Scroll { target, .. }
        | ResolvedStep::Move(target) => inside(target.point),
        ResolvedStep::Drag { from, to, via } => {
            inside(from.point) && inside(to.point) && via.iter().all(|point| inside(*point))
        }
        _ => true,
    }
}

fn display_scale(frame: &Observation, roi: Rect) -> Option<f64> {
    let right = roi.x.checked_add_unsigned(roi.width.checked_sub(1)?)?;
    let bottom = roi.y.checked_add_unsigned(roi.height.checked_sub(1)?)?;
    frame
        .monitors
        .iter()
        .find(|m| m.bounds.contains(roi.x, roi.y) && m.bounds.contains(right, bottom))
        .map(|m| m.scale_factor)
}

// FrameGate identifies a single stroke but doesn't expose its extent. Keep
// the two-pixel limit unless the whole stroke belongs to one native 2x display.
fn caret_fits(before: &Observation, after: &Observation, roi: Rect, allow_retina: bool) -> bool {
    let bounds = before.bounds;
    let native = allow_retina && before.frame.dimensions() == (bounds.width, bounds.height);
    if native && display_scale(before, roi) == Some(2.0) {
        return true;
    }
    let Some((x, y, width, height)) = crate::frame::frame_roi(before, roi) else {
        return false;
    };
    let (mut left, mut top, mut right, mut bottom) = (x + width, y + height, x, y);
    for row in y..y + height {
        for col in x..x + width {
            let a = before.frame.get_pixel(col, row);
            let b = after.frame.get_pixel(col, row);
            if (0..3).any(|c| a[c].abs_diff(b[c]) > 3) {
                left = left.min(col);
                top = top.min(row);
                right = right.max(col);
                bottom = row;
            }
        }
    }
    if right - left < 2 {
        return true;
    }
    let (Some(x), Some(y)) = (
        bounds.x.checked_add_unsigned(left),
        bounds.y.checked_add_unsigned(top),
    ) else {
        return false;
    };
    native
        && display_scale(
            before,
            Rect {
                x,
                y,
                width: right - left + 1,
                height: bottom - top + 1,
            },
        ) == Some(2.0)
}

// A maximized Windows window can extend past the monitor by its invisible
// resize border. Only use the visible frame if both captures agree on it.
fn visible_frame(
    before: &Observation,
    after: &Observation,
    evidence: impl Fn(&Observation) -> Option<(WindowIdentity, WindowGeometry)>,
) -> Option<Rect> {
    let window = before.active_window.as_ref()?;
    let (identity, geometry) = evidence(before)?;
    if identity.id.trim().is_empty()
        || identity.id != window.id
        || identity.app != window.app
        || geometry.outer_bounds != window.bounds?
        || evidence(after)? != (identity, geometry)
    {
        return None;
    }
    let visible = geometry.visible_frame_bounds?;
    let right = visible
        .x
        .checked_add_unsigned(visible.width.checked_sub(1)?)?;
    let bottom = visible
        .y
        .checked_add_unsigned(visible.height.checked_sub(1)?)?;
    let contains = |r: Rect| r.contains(visible.x, visible.y) && r.contains(right, bottom);
    if !contains(geometry.outer_bounds) {
        return None;
    }
    let mut displays = before.monitors.iter().filter(|m| contains(m.bounds));
    displays.next()?;
    if displays.next().is_some() {
        return None;
    }
    crate::frame::frame_roi(before, visible)?;
    Some(visible)
}

/// The part of the screen that no longer matches the card the user approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drift {
    Display,
    Window,
    /// The same window under another title.
    WindowTitle,
    TargetArea,
    WholeWindow,
    WholeScreen,
    Evidence,
}

impl Drift {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Window => "window",
            Self::WindowTitle => "window_title",
            Self::TargetArea => "target_area",
            Self::WholeWindow => "whole_window",
            Self::WholeScreen => "whole_screen",
            Self::Evidence => "evidence",
        }
    }

    pub(super) fn reason(self) -> ReviewRejection {
        match self {
            Self::Display => ReviewRejection::DisplayChanged,
            Self::Window | Self::WindowTitle => ReviewRejection::FocusChanged,
            Self::TargetArea | Self::WholeWindow | Self::WholeScreen => {
                ReviewRejection::TargetChanged
            }
            Self::Evidence => ReviewRejection::EvidenceUnavailable,
        }
    }
}

// The human pointer can move independently of the target during confirmation.
pub(super) fn recheck(
    before: &Observation,
    after: &Observation,
    pin: &ResolvedAction,
    evidence: impl Fn(&Observation) -> Option<(WindowIdentity, WindowGeometry)>,
) -> Result<(), Drift> {
    use crate::frame::{FrameGate, RoiComparison};
    if before.bounds != after.bounds
        || before.bounds != pin.bounds
        || before.monitors != after.monitors
        || before.frame.dimensions() != after.frame.dimensions()
        || !on_display(pin, &after.monitors)
    {
        return Err(Drift::Display);
    }
    if before.active_window != after.active_window {
        let untitled = |frame: &Observation| {
            let window = frame.active_window.clone()?;
            Some(crate::desktop::WindowInfo {
                title: String::new(),
                ..window
            })
        };
        return Err(if untitled(before) == untitled(after) {
            Drift::WindowTitle
        } else {
            Drift::Window
        });
    }
    // A passive sample or a collapsed raster cannot establish the reviewed
    // location, even if both buffers are byte-for-byte equal.
    let (width, height) = before.frame.dimensions();
    if pin.observation_id != before.observation_id
        || before.observation_id == 0
        || after.observation_id == 0
        || width < before.bounds.width.min(2)
        || height < before.bounds.height.min(2)
    {
        return Err(Drift::Evidence);
    }
    if before.frame == after.frame {
        return Ok(());
    }
    // A stroke over a pin could be a changed glyph. Check each endpoint
    // independently, even when its box coincides with the focused window.
    let frames = FrameGate::default();
    let check_target = |target: ResolvedTarget| {
        let roi = target
            .bounds
            .or_else(|| motion::target_roi(before.bounds, target, None))
            .ok_or(Drift::Evidence)?;
        match frames.compare_roi(before, after, roi) {
            RoiComparison::Unchanged => Ok(()),
            RoiComparison::Inconclusive => Err(Drift::Evidence),
            _ => Err(Drift::TargetArea),
        }
    };
    let allow_retina = match &pin.step {
        ResolvedStep::Move(target)
        | ResolvedStep::Click { target, .. }
        | ResolvedStep::Scroll { target, .. } => {
            check_target(*target)?;
            true
        }
        ResolvedStep::Drag { from, to, .. } => {
            check_target(*from)?;
            check_target(*to)?;
            true
        }
        // Without a spatial pin, the wider caret exception is specific to
        // plain Enter. It must not extend to destructive key combinations.
        ResolvedStep::Key { chord } => plain_enter(chord),
        _ => false,
    };
    // Quartz projects a spanning window using one display's scale, which
    // can omit content on the far side. Use the full capture when uncertain.
    let roi = before
        .active_window
        .as_ref()
        .and_then(|w| w.bounds)
        .filter(|r| {
            display_scale(before, *r).is_some() && crate::frame::frame_roi(before, *r).is_some()
        })
        .or_else(|| match pin.step {
            // Opening a URL still requires the whole capture to stay unchanged.
            ResolvedStep::OpenUrl(_) => None,
            _ => visible_frame(before, after, evidence),
        })
        .unwrap_or(before.bounds);
    match frames.compare_roi(before, after, roi) {
        RoiComparison::Unchanged => Ok(()),
        RoiComparison::CursorFlickerOnly if caret_fits(before, after, roi, allow_retina) => Ok(()),
        RoiComparison::Inconclusive => Err(Drift::Evidence),
        _ if roi == before.bounds => Err(Drift::WholeScreen),
        _ => Err(Drift::WholeWindow),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recheck(
        before: &Observation,
        after: &Observation,
        pin: &ResolvedAction,
        evidence: impl Fn(&Observation) -> Option<(WindowIdentity, WindowGeometry)>,
    ) -> Result<(), ReviewRejection> {
        super::recheck(before, after, pin, evidence).map_err(Drift::reason)
    }

    /// Enter was approved in the address bar of a page that keeps changing.
    #[test]
    fn an_approved_enter_names_the_check_that_a_live_page_fails() {
        let window = Rect {
            x: 20,
            y: 10,
            width: 320,
            height: 240,
        };
        let mut page = obs_with(image::RgbaImage::from_pixel(
            400,
            300,
            image::Rgba([250, 250, 250, 255]),
        ));
        page.active_window = Some(crate::desktop::WindowInfo {
            id: "7".into(),
            title: "New tab".into(),
            app: Some("browser.exe".into()),
            editable: Some(true),
            bounds: Some(window),
        });
        page.monitors.push(crate::desktop::MonitorInfo {
            id: "1".into(),
            bounds: page.bounds,
            scale_factor: 1.0,
            primary: true,
            work_area: None,
        });
        let painted = |x, y, width, height, shade: u8| {
            let mut after = page.clone();
            after.observation_id = 2;
            let frame = Arc::make_mut(&mut after.frame);
            for (x, y) in (x..x + width).flat_map(|x| (y..y + height).map(move |y| (x, y))) {
                frame.put_pixel(x, y, image::Rgba([shade, shade, shade, 255]));
            }
            after
        };
        let enter = ResolvedStep::Key {
            chord: vec!["Enter".into()],
        };
        let click = ResolvedStep::Click {
            target: ResolvedTarget {
                point: (200, 150),
                bounds: None,
            },
            button: MouseButton::Left,
            count: 1,
        };
        let check = |step: &ResolvedStep, after: &Observation| {
            let pin = ResolvedAction {
                observation_id: page.observation_id,
                bounds: page.bounds,
                step: step.clone(),
            };
            super::recheck(&page, after, &pin, |_| None).map_err(Drift::code)
        };
        let mut loaded = page.clone();
        loaded.active_window.as_mut().unwrap().title = "Example".into();
        let mut other = loaded.clone();
        other.active_window.as_mut().unwrap().id = "8".into();
        for (after, expected) in [
            (painted(60, 20, 1, 14, 0), Ok(())),                   // caret
            (painted(370, 20, 20, 200, 0), Ok(())),                // another window
            (painted(40, 40, 280, 90, 235), Err("whole_window")),  // suggestions
            (painted(300, 200, 12, 12, 120), Err("whole_window")), // animation
            (painted(40, 180, 60, 18, 240), Err("whole_window")),  // hover
            (loaded, Err("window_title")),
            (other, Err("window")),
        ] {
            assert_eq!(check(&enter, &after), expected);
        }
        assert_eq!(
            check(&click, &painted(195, 145, 12, 12, 0)),
            Err("target_area")
        );
        assert_eq!(
            check(&click, &painted(40, 220, 12, 12, 0)),
            Err("whole_window")
        );
    }

    #[test]
    fn authority_and_target_requirements_are_distinct() {
        assert!(!CommandOrigin::Companion.can_remember());
        for (effect, authority, input) in [
            (Effect::ReadOnly, false, false),
            (Effect::DesktopInput, true, true),
            (Effect::ExternalInput, true, true),
            (Effect::StillExport, true, false),
        ] {
            assert_eq!(effect.requires_execution_authority(), authority);
            assert_eq!(effect.requires_target_preflight(), input);
            assert_eq!(effect.is_actuation(), input);
        }
    }

    fn obs_with(frame: image::RgbaImage) -> Observation {
        Observation {
            observation_id: 1,
            captured_at: Instant::now(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: frame.width(),
                height: frame.height(),
            },
            frame: Arc::new(frame),
            monitors: vec![],
            active_window: None,
            pointer: None,
        }
    }

    #[test]
    fn recheck_ignores_isolated_vertical_caret_blink_but_blocks_other_edits() {
        let base = image::RgbaImage::from_pixel(64, 48, image::Rgba([10, 10, 10, 255]));
        let before = obs_with(base.clone());

        let pin = ResolvedAction {
            observation_id: before.observation_id,
            bounds: before.bounds,
            step: ResolvedStep::Text("x".into()),
        };
        let mut caret = base.clone();
        for y in 10..26 {
            caret.put_pixel(20, y, image::Rgba([240, 240, 240, 255]));
        }
        assert_eq!(recheck(&before, &obs_with(caret), &pin, |_| None), Ok(()));

        let mut dot = base.clone();
        dot.put_pixel(20, 10, image::Rgba([240, 240, 240, 255]));
        assert!(matches!(
            recheck(&before, &obs_with(dot), &pin, |_| None),
            Err(ReviewRejection::TargetChanged)
        ));

        let mut wide = base;
        for y in 10..26 {
            for x in 20..23 {
                wide.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
            }
        }
        assert!(matches!(
            recheck(&before, &obs_with(wide), &pin, |_| None),
            Err(ReviewRejection::TargetChanged)
        ));
    }

    fn maximized() -> (Observation, Observation, ResolvedAction, WindowGeometry) {
        use crate::desktop::{MonitorInfo, WindowInfo};

        let mut before = obs_with(image::RgbaImage::new(128, 64));
        let visible = Rect {
            width: 64,
            height: 56,
            ..before.bounds
        };
        let outer = Rect {
            x: -8,
            y: -8,
            width: 80,
            height: 72,
        };
        for x in [0, 64] {
            before.monitors.push(MonitorInfo {
                id: x.to_string(),
                bounds: Rect {
                    x,
                    width: 64,
                    ..before.bounds
                },
                scale_factor: 1.0,
                primary: x == 0,
                work_area: None,
            });
        }
        before.active_window = Some(WindowInfo {
            id: "editor".into(),
            title: String::new(),
            app: None,
            editable: Some(true),
            bounds: Some(outer),
        });
        let pin = ResolvedAction {
            observation_id: before.observation_id,
            bounds: before.bounds,
            step: ResolvedStep::Key {
                chord: vec!["Enter".into()],
            },
        };
        let geometry = WindowGeometry {
            outer_bounds: outer,
            visible_frame_bounds: Some(visible),
        };
        let mut after = before.clone();
        after.observation_id = 2;
        Arc::make_mut(&mut after.frame).put_pixel(100, 10, image::Rgba([255; 4]));
        (before, after, pin, geometry)
    }

    fn foreground(frame: &Observation) -> WindowIdentity {
        WindowIdentity::from(frame.active_window.as_ref().unwrap())
    }

    #[test]
    fn maximized_enter_checks_the_visible_frame_at_both_captures() {
        let (before, mut after, pin, geometry) = maximized();
        let evidence = |frame: &Observation| Some((foreground(frame), geometry));
        assert_eq!(recheck(&before, &after, &pin, evidence), Ok(()));
        after.observation_id = 3;
        Arc::make_mut(&mut after.frame).put_pixel(63, 55, image::Rgba([255; 4]));
        assert!(matches!(
            recheck(&before, &after, &pin, evidence),
            Err(ReviewRejection::TargetChanged)
        ));
    }

    #[test]
    fn maximized_enter_requires_matching_observation_evidence() {
        let (before, after, pin, geometry) = maximized();
        let original = (foreground(&before), geometry);
        let mut changed = original.clone();
        changed.1.visible_frame_bounds.as_mut().unwrap().height -= 1;
        let mut reused = original.clone();
        reused.0.process_id = Some(42);
        let mut stale = original.clone();
        stale.1.outer_bounds.x += 1;
        for other in [None, Some(changed), Some(reused), Some(stale)] {
            let result = recheck(&before, &after, &pin, |frame| {
                if frame.observation_id == before.observation_id {
                    Some(original.clone())
                } else {
                    other.clone()
                }
            });
            assert!(matches!(result, Err(ReviewRejection::TargetChanged)));
        }
    }

    #[test]
    fn maximized_enter_rejects_missing_empty_or_spanning_frames() {
        let (before, after, pin, mut geometry) = maximized();
        let visible = geometry.visible_frame_bounds.unwrap();
        for width in [None, Some(0), Some(65)] {
            geometry.visible_frame_bounds = width.map(|width| Rect { width, ..visible });
            let result = recheck(&before, &after, &pin, |f| Some((foreground(f), geometry)));
            assert!(matches!(result, Err(ReviewRejection::TargetChanged)));
        }
    }

    #[test]
    fn maximized_enter_requires_the_entire_frame_inside_the_capture() {
        let (mut before, mut after, mut pin, geometry) = maximized();
        before.bounds.x = 1;
        after.bounds = before.bounds;
        pin.bounds = before.bounds;
        let result = recheck(&before, &after, &pin, |f| Some((foreground(f), geometry)));
        assert!(matches!(result, Err(ReviewRejection::TargetChanged)));
    }

    #[test]
    fn maximized_actions_check_only_the_visible_frame() {
        let (before, after, mut pin, geometry) = maximized();
        let target = ResolvedTarget {
            point: (12, 12),
            bounds: Some(Rect {
                x: 10,
                y: 10,
                width: 4,
                height: 4,
            }),
        };
        let mut inside = after.clone();
        Arc::make_mut(&mut inside.frame).put_pixel(63, 55, image::Rgba([255; 4]));
        for step in [
            ResolvedStep::StillExport,
            ResolvedStep::Move(target),
            ResolvedStep::Click {
                target,
                button: MouseButton::Left,
                count: 1,
            },
            ResolvedStep::Drag {
                from: target,
                to: target,
                via: vec![],
            },
            ResolvedStep::Scroll { target, delta: 1 },
            ResolvedStep::Key {
                chord: vec!["Ctrl".into(), "Enter".into()],
            },
            ResolvedStep::Text("x".into()),
            ResolvedStep::Wait(Duration::from_millis(1)),
            ResolvedStep::LaunchApp("editor".into()),
            ResolvedStep::FocusWindow("editor".into()),
        ] {
            pin.step = step;
            let check = |after| recheck(&before, after, &pin, |f| Some((foreground(f), geometry)));
            assert_eq!(check(&after), Ok(()), "{:?}", pin.step);
            assert!(
                matches!(check(&inside), Err(ReviewRejection::TargetChanged)),
                "{:?}",
                pin.step
            );
        }
    }

    #[test]
    fn maximized_window_does_not_hide_a_changed_target_on_another_display() {
        let (before, after, mut pin, geometry) = maximized();
        pin.step = ResolvedStep::Click {
            target: ResolvedTarget {
                point: (100, 10),
                bounds: Some(Rect {
                    x: 98,
                    y: 8,
                    width: 4,
                    height: 4,
                }),
            },
            button: MouseButton::Left,
            count: 1,
        };
        let result = recheck(&before, &after, &pin, |f| Some((foreground(f), geometry)));
        assert!(matches!(result, Err(ReviewRejection::TargetChanged)));
    }

    #[test]
    fn maximized_open_url_still_checks_the_full_capture() {
        let (before, after, mut pin, geometry) = maximized();
        pin.step = ResolvedStep::OpenUrl("https://example.com/".into());
        let result = recheck(&before, &after, &pin, |f| Some((foreground(f), geometry)));
        assert!(matches!(result, Err(ReviewRejection::TargetChanged)));
    }

    #[test]
    fn progress_counts_a_dot_edit_but_not_a_caret_blink() {
        // The progress guard trusts compare_roi: a 4x4 dot appearing is real
        // progress, a blinking caret is not, and a disconnected glyph edit
        // (dot over stem, like a typed i) is progress too.
        let base = image::RgbaImage::from_pixel(200, 200, image::Rgba([10, 10, 10, 255]));
        let before = obs_with(base.clone());
        let paint = |blocks: &[(u32, u32, u32, u32)]| {
            let mut frame = base.clone();
            for &(x, y, w, h) in blocks {
                for row in y..y + h {
                    for col in x..x + w {
                        frame.put_pixel(col, row, image::Rgba([240, 240, 240, 255]));
                    }
                }
            }
            obs_with(frame)
        };
        assert!(progressed(&before, &paint(&[(50, 40, 4, 4)])));
        assert!(progressed(
            &before,
            &paint(&[(50, 40, 2, 2), (50, 44, 2, 10)])
        ));
        assert!(!progressed(&before, &paint(&[(50, 40, 2, 16)])));
    }

    fn click(x: f64, y: f64, button: MouseButton, count: u8) -> Update {
        Update::Ready(Action::Click {
            target: Target::Point(NormPoint { x, y }),
            button,
            count,
        })
    }

    #[test]
    fn neighboring_point_clicks_keep_the_streak_even_after_a_block() {
        let mut guard = RepeatGuard::default();
        for step in 0..5 {
            let offset = f64::from(step) * 0.004;
            let update = click(0.25 + offset, 0.5 - offset, MouseButton::Left, 1);
            assert_eq!(guard.blocks(&update), step >= 3);
        }

        let mut boundary = RepeatGuard::default();
        for step in 0..4 {
            let x = if step < 3 { 0.25 } else { 0.258 };
            assert_eq!(
                boundary.blocks(&click(x, 0.5, MouseButton::Left, 1)),
                step == 3
            );
        }
    }

    #[test]
    fn either_axis_button_or_count_can_break_a_point_click_streak() {
        let original = click(0.25, 0.5, MouseButton::Left, 1);
        for different in [
            click(0.259, 0.5, MouseButton::Left, 1),
            click(0.25, 0.509, MouseButton::Left, 1),
            click(0.25, 0.5, MouseButton::Right, 1),
            click(0.25, 0.5, MouseButton::Left, 2),
        ] {
            let mut guard = RepeatGuard::default();
            for _ in 0..3 {
                assert!(!guard.blocks(&original));
            }
            assert!(!guard.blocks(&different));
            assert!(!guard.blocks(&original));
        }
    }
}
