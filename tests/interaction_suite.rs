//! Scripted desktop regressions. No files, installed programs or real input are touched.
#[allow(dead_code)]
#[path = "control_support.rs"]
mod support;
use flydive::{
    control::*,
    desktop::{CaptureRequest, FocusKind, FocusedDialog, MenuItem, MouseButton, NormPoint},
    models::Target,
};
use std::sync::Arc;
use support::{Harness, envelope};

fn desktop(app: &str, title: &str) -> Arc<Harness> {
    let io = Arc::new(Harness::default());
    *io.front.lock().unwrap() = Some(app.into());
    *io.title.lock().unwrap() = Some(title.into());
    io
}

fn explorer() -> Arc<Harness> {
    desktop("explorer.exe", "Local Disk (D:)")
}

fn click() -> Update {
    Update::Ready(Action::Click {
        target: Target::Point(NormPoint { x: 0.9312, y: 0.1668 }),
        button: MouseButton::Left,
        count: 1,
    })
}

fn key(keys: &[&str]) -> Update {
    Update::Ready(Action::Key { chord: keys.iter().map(|s| s.to_string()).collect() })
}

fn text(s: &str) -> Update {
    Update::Ready(Action::Text(s.into()))
}

async fn send(c: &ControlHandle, update: Update) -> ResultMsg {
    c.observe(CaptureRequest::default()).await.unwrap();
    c.submit(envelope(&c.status().await.unwrap()), update).await.unwrap()
}

async fn refused(io: Arc<Harness>, update: Update, reason: &str) {
    let c = io.start().await;
    let result = send(&c, update).await;
    assert!(io.applied.lock().unwrap().is_empty(), "unexpected input {result:?}");
    assert_eq!(c.status().await.unwrap().review_id, None, "unnecessary card {result:?}");
    assert!(matches!(&result, ResultMsg::Failed(s) if s.contains(reason)), "{result:?}");
}

#[tokio::test]
async fn clip_pdf_picture_is_not_a_live_dialog() {
    for name in [None, Some("OK"), Some("Cancel")] {
        let io = desktop("msedge.exe", "Guide.PDF - Microsoft Edge");
        *io.label.lock().unwrap() = name.map(str::to_owned);
        refused(io, click(), "document").await;
    }
}

#[tokio::test]
async fn clip_explorer_needs_an_edit_field_before_typing_a_folder_name() {
    for focus in [None, Some(FocusKind::Unknown), Some(FocusKind::Item)] {
        let io = explorer();
        *io.focus.lock().unwrap() = focus;
        refused(io, text("SmartFactory"), "field").await;
    }
}

#[tokio::test]
async fn clip_context_menu_never_receives_a_folder_name_or_a_paste() {
    for update in [text("SmartFactory"), Update::SemanticAction {
        intent: "clipboard_paste".into(), target: "SmartFactory".into(), expected_effect: "Rename".into()
    }] {
        let io = explorer();
        *io.dialog.lock().unwrap() = Some(FocusedDialog {
            menu: vec![MenuItem { name:"Open".into(), key: Some('o') }],
            ..Default::default()
        });
        refused(io, update, "menu").await;
    }
}

fn denied() -> FocusedDialog {
    FocusedDialog {
        text: "1 Interrupted Action\nError 0x80070522: A required privilege is not held by the client.".into(),
        focus: Some("Try Again".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn clip_permission_error_prevents_blind_retry_and_explains_why() {
    for update in [click(), key(&["Enter"]), key(&["Space"])] {
        let io = explorer();
        *io.dialog.lock().unwrap() = Some(denied());
        *io.label.lock().unwrap() = Some("Try Again".into());
        refused(io, update, "0x80070522").await;
    }
}

#[tokio::test]
async fn clip_already_searching_does_not_ask_for_or_inject_enter() {
    let io = desktop("explorer.exe", "SmartFactory - Search Results in Local Disk (D:)");
    *io.focus.lock().unwrap() = Some(FocusKind::Search);
    refused(io, key(&["Enter"]), "search").await;
}

async fn routine(io: Arc<Harness>, update: Update) {
    let c = io.start().await;
    let result = send(&c, update).await;
    assert!(matches!(&result, ResultMsg::Executed { .. } | ResultMsg::Verified(_)), "{result:?}");
    assert_eq!(io.applied.lock().unwrap().len(), 1);
    assert_eq!(c.status().await.unwrap().review_id, None);
}

#[tokio::test]
async fn real_pdf_controls_scroll_and_other_apps_still_work() {
    use std::sync::atomic::Ordering;
    let io = desktop("msedge.exe", "Guide.pdf - Microsoft Edge");
    io.document_control.store(true, Ordering::Relaxed);
    *io.label.lock().unwrap() = Some("Next page".into());
    routine(io, click()).await;
    let io = desktop("msedge.exe", "Guide.pdf - Microsoft Edge");
    routine(io, Update::Ready(Action::Scroll {
        target: Target::Point(NormPoint { x: 0.4, y: 0.5 }), delta: -3,
    })).await;
    routine(desktop("explorer.exe","Guide.pdf - Search Results in Downloads"), click()).await;
    routine(desktop("msedge.exe", "Help site"),click()).await;
}

#[tokio::test]
async fn grounded_and_semantic_clicks_cannot_press_a_picture() {
    for update in [
        Update::Ready(Action::Click {
            target: Target::Query("Download".into()),
            button: MouseButton::Left, count: 1,
        }),
        Update::SemanticAction {
            intent:"click".into(), target:"Download".into(), expected_effect:"Download file".into()
        }
    ] {
        refused(desktop("msedge.exe", "Setup.pdf - Edge"), update, "document").await;
    }
}

#[tokio::test]
async fn explorer_routine_edits_searches_and_folder_navigation_are_quiet() {
    use FocusKind::*;
    for (focus, update) in [
        (ExplorerRename, text("SmartFactory")),
        (ExplorerSearch, text("SmartFactory")),
        (ExplorerAddress, text(r"\\server\shared\SOP\Hệ thống\")),
        (ExplorerFolder, text(r"D:\Downloads\")),
        (ExplorerRename, key(&["Enter"])),
        (ExplorerSearch, key(&["Enter"])),
        (ExplorerFolder, key(&["Enter"])),
        (ExplorerSearch, key(&["Backspace"])),
        (ExplorerRename, key(&["Delete"])),
        (Item, key(&["ctrl","v"])),
    ] {
        let io = explorer();
        *io.focus.lock().unwrap() = Some(focus);
        routine(io, update).await;
    }
}

#[tokio::test]
async fn explorer_refuses_wrong_role_and_focus_drift_in_the_same_window() {
    use FocusKind::*;
    for (focus, update) in [
        (ExplorerAddress, text("SmartFactory")),
        (ExplorerFolder, text("SmartFactory")),
        (ExplorerAddress, text("cmd /c echo hello")),
        (ExplorerAddress, text("C:\\Work\\\n")),
        (ExplorerRename, text("folder\tname")),
        (ExplorerRename, text(r"D:\Work")),
        (ExplorerRename, text("name\n")),
    ] {
        let io = explorer();
        *io.focus.lock().unwrap() = Some(focus);
        refused(io, update, "field").await;
    }
    for update in [text("SmartFactory"),key(&["Enter"])] {
        let io = explorer();
        io.focus_samples.lock().unwrap().extend([ExplorerRename, ExplorerAddress]);
        refused(io, update, "stale_target").await;
    }
}

#[tokio::test]
async fn an_edit_request_cannot_silently_turn_into_a_search() {
    let io = explorer();
    let c = io.start().await;
    *io.focus.lock().unwrap() = Some(FocusKind::Item);
    let result = send(&c,key(&["F2"])).await;
    assert!(matches!(result,ResultMsg::Executed{..}));
    *io.focus.lock().unwrap() = Some(FocusKind::ExplorerSearch);
    let result = send(&c,text("SmartFactory")).await;
    assert!(matches!(&result,ResultMsg::Failed(s) if s.contains("field")), "{result:?}");
    assert_eq!(io.applied.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn copy_error_after_paste_beats_a_changed_screen_and_cancel_is_allowed() {
    let io = explorer();
    *io.focus.lock().unwrap() = Some(FocusKind::Item);
    *io.next_dialog.lock().unwrap() = Some(denied());
    let c = io.start().await;
    let result = send(&c,key(&["Ctrl","v"])).await;
    assert!(matches!(&result, ResultMsg::AppliedUnverified{reason,..} if reason.contains("0x80070522") && reason.contains("destination")), "{result:?}");
    assert_eq!(io.applied.lock().unwrap().len(), 1);
    *io.label.lock().unwrap() = Some("Cancel".into());
    let _ = send(&c,click()).await;
    assert_eq!(io.applied.lock().unwrap().len(), 2);
    assert_eq!(c.status().await.unwrap().review_id,None);
}

#[tokio::test]
async fn harmless_retry_and_uncertain_enter_keep_different_rules() {
    let io = explorer();
    *io.dialog.lock().unwrap() = Some(FocusedDialog {text: "Temporarily unavailable".into(),focus: Some("Try again".into()), ..Default::default()});
    *io.label.lock().unwrap() = Some("Try Again".into());
    routine(io, click()).await;
    for (focus, action) in [
        (FocusKind::ExplorerAddress, key(&["Enter"])),
        (FocusKind::Unknown, key(&["Enter"])),
        (FocusKind::Item, key(&["Delete"])),
        (FocusKind::Risky, key(&["Enter"])),
    ] {
        let io = explorer();
        *io.focus.lock().unwrap() = Some(focus);
        let c = io.start().await;
        let result = send(&c,action).await;
        assert!(c.status().await.unwrap().review_id.is_some(), "{focus:?} {result:?}");
        assert!(io.applied.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn pdf_viewers_and_punctuation_titles_reject_document_pictures() {
    for (app, title) in [
        ("foxitreader.exe", "Manual"),
        ("acrobat", "Manual"),
        ("msedge.exe", "Guide.pdf, page 3 - Microsoft Edge"),
        ("chrome.exe", "SOP.pdf: Install - Google Chrome"),
    ] {
        refused(desktop(app, title), click(), "document").await;
    }
}

#[tokio::test]
async fn explorer_new_folder_button_and_localized_search_results_are_guarded() {
    for button in ["New folder", "Thư mục mới", "Rename (F2)", "&Rename"] {
        let io = explorer();
        let c = io.start().await;
        *io.label.lock().unwrap() = Some(button.into());
        let first = send(&c, click()).await;
        assert!(matches!(first, ResultMsg::Verified(_)), "{button}: {first:?}");
        *io.focus.lock().unwrap() = Some(FocusKind::ExplorerSearch);
        let second = send(&c, text("SmartFactory")).await;
        assert!(matches!(&second, ResultMsg::Failed(s) if s.contains("field")), "{button}: {second:?}");
        assert_eq!(io.applied.lock().unwrap().len(), 1);
    }
    let io = desktop("explorer.exe", "SmartFactory - Search Results");
    *io.focus.lock().unwrap() = Some(FocusKind::ExplorerSearch);
    refused(io, key(&["Enter"]), "search").await;
}

#[tokio::test]
async fn copy_error_covers_drag_vietnamese_dialog_cancel_and_step_confirm() {
    let drag = || {
        Update::Ready(Action::Drag {
            from: Target::Point(NormPoint { x: 0.2, y: 0.3 }),
            to: Target::Point(NormPoint { x: 0.7, y: 0.3 }),
            via: vec![],
        })
    };
    for (text_body, expected) in [
        (
            "1 Interrupted Action\nError 0x80070522: A required privilege is not held by the client.",
            "0x80070522",
        ),
        (
            "Destination Folder Access Denied\nYou'll need to provide administrator permission to copy to this folder.",
            "denied access",
        ),
        ("Lỗi sao chép\nTruy cập bị từ chối khi ghi vào thư mục đích.", "denied access"),
    ] {
        let io = explorer();
        *io.next_dialog.lock().unwrap() = Some(FocusedDialog {
            text: text_body.into(),
            focus: Some("Try Again".into()),
            ..Default::default()
        });
        let c = io.start().await;
        let result = send(&c, drag()).await;
        assert!(
            matches!(&result, ResultMsg::AppliedUnverified { reason, .. } if reason.contains(expected)),
            "{text_body}: {result:?}"
        );
        // Clicking Cancel on the error dialog is allowed and not reported as a failed copy.
        *io.label.lock().unwrap() = Some("Cancel".into());
        let cancel = send(&c, click()).await;
        assert!(matches!(cancel, ResultMsg::Verified(_)), "{cancel:?}");
    }

    // Even in StepConfirm mode, clicking Try Again on a copy error is prevented without a Confirm card.
    let io = explorer();
    *io.dialog.lock().unwrap() = Some(denied());
    *io.label.lock().unwrap() = Some("Try Again".into());
    let mut cfg = support::config();
    cfg.execution_mode = ExecutionMode::StepConfirm;
    let c = io.start_with_config(cfg).await;
    let result = send(&c, click()).await;
    assert!(matches!(&result, ResultMsg::Failed(s) if s.contains("0x80070522")), "{result:?}");
    assert_eq!(c.status().await.unwrap().review_id, None);
    assert!(io.applied.lock().unwrap().is_empty());
}
