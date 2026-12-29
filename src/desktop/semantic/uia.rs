//! One bounded UIA request per windowless, supervised copy of FlyDive.
//! The parent never creates a COM object or waits for an apartment to exit.

#[cfg(windows)]
use std::process::ExitCode;
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{
    control::EntryEvidenceRef,
    desktop::{
        DesktopError, EntryEvidence, EntryReason, EntrySource, EntryState, FocusKind,
        FocusedDialog, FocusedInput, LABEL_CLOSES, LABEL_SETTING, LABEL_TAB, MenuItem, Rect,
        SemanticSnapshot, WindowIdentity,
        semantic::{
            ENTRY_TIMEOUT, FOCUS_TIMEOUT, PLACE_TIMEOUT, SemanticNode, SemanticProvider,
            SnapshotBuilder, SnapshotLimits,
        },
    },
    subprocess::{
        HelperConfig, HelperError, HelperKind, OsSupervisor, STATELESS_TIMEOUT, Supervisor,
    },
    surface::SurfaceBindingRef,
};

const HELPER_ARG: &str = "--flydive-uia-helper";
const MAX_REQUEST: usize = 64 * 1024;
const MAX_REPLY: usize = 2 * 1024 * 1024;
/// Long enough for a slow helper start and a program that handles the press.
const PRESS_TIMEOUT: Duration = Duration::from_millis(1500);

// A host embedding the library might not dispatch the private helper switch.
// Only advertise UIA when the executable installed the pre-CLI handler.
static HELPER_EXE: OnceLock<PathBuf> = OnceLock::new();

#[derive(Serialize, Deserialize)]
#[serde(remote = "SnapshotLimits")]
struct Limits {
    nodes: usize,
    depth: usize,
    string_bytes: usize,
    timeout: Duration,
}

#[derive(Serialize, Deserialize)]
enum Query {
    FocusedEntry,
    FocusedInput,
    FocusKind,
    FocusedDialog,
    DialogAt(i32, i32),
    LabelAt(i32, i32),
    DocumentControl(i32, i32),
    ElementBox {
        drawn: Rect,
        name: Option<String>,
    },
    PressAt {
        point: (i32, i32),
        window: usize,
    },
    Snapshot {
        binding: SurfaceBindingRef,
        topology_revision: u64,
        excluded_apps: Vec<String>,
        #[serde(with = "Limits")]
        limits: SnapshotLimits,
    },
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Entry {
        window: WindowIdentity,
        protected: bool,
    },
    Input(Option<FocusedInput>),
    Focus(FocusKind),
    Dialog(Option<FocusedDialog>),
    Label(Option<String>),
    DocumentControl(bool),
    ElementBox(Option<(Rect, bool)>),
    /// None when the control may or may not have acted.
    Pressed(Option<bool>),
    Snapshot(SemanticSnapshot),
    Unavailable(EntryReason),
}

impl Reply {
    fn into_entry(self, sampled_mono_us: u64) -> Result<EntryEvidence, DesktopError> {
        let (window, state, reason) = match self {
            Self::Entry { window, protected } => (
                Some(window),
                if protected {
                    EntryState::Protected
                } else {
                    EntryState::Clear
                },
                None,
            ),
            Self::Unavailable(reason) => (None, EntryState::Unavailable, Some(reason)),
            _ => return Err(transport_error(HelperError::Io)),
        };
        Ok(EntryEvidence {
            window,
            sample: EntryEvidenceRef {
                source: EntrySource::Uia,
                sampled_mono_us,
                state,
                reason,
            },
        })
    }
}

struct Client {
    executable: &'static PathBuf,
    clock_origin: Instant,
}

pub(super) fn provider(clock_origin: Instant) -> Option<Arc<dyn SemanticProvider>> {
    Some(Arc::new(Client {
        executable: HELPER_EXE.get()?,
        clock_origin,
    }))
}

fn transport_error(error: HelperError) -> DesktopError {
    match error {
        HelperError::ContainmentUnavailable => {
            DesktopError::Unavailable("helper_containment_unavailable".into())
        }
        // The coordinator backs off only the failed operation.
        _ => DesktopError::Backend(format!("UIA helper: {error:?}")),
    }
}

impl Client {
    async fn dialog(&self, query: Query) -> Result<Option<FocusedDialog>, DesktopError> {
        match self.query(query).await? {
            (_, Reply::Dialog(dialog)) => Ok(dialog),
            (_, Reply::Unavailable(reason)) => {
                Err(DesktopError::Unavailable(format!("UIA dialog: {reason:?}")))
            }
            _ => Err(transport_error(HelperError::Io)),
        }
    }

    async fn query(&self, query: Query) -> Result<(u64, Reply), DesktopError> {
        self.exchange(query).await.map_err(transport_error)
    }

    async fn exchange(&self, mut query: Query) -> Result<(u64, Reply), HelperError> {
        let started = Instant::now();
        let (kind, timeout) = match &query {
            Query::FocusedEntry => (HelperKind::SemanticEntry, ENTRY_TIMEOUT),
            // A slow helper start may take longer. Neither holds back a password check.
            Query::FocusedInput
            | Query::FocusedDialog
            | Query::DialogAt(..)
            | Query::DocumentControl(..)
            | Query::LabelAt(..) => (HelperKind::SemanticEntry, 2 * STATELESS_TIMEOUT),
            Query::FocusKind => (HelperKind::SemanticEntry, FOCUS_TIMEOUT),
            Query::ElementBox { .. } => (HelperKind::SemanticEntry, PLACE_TIMEOUT),
            Query::PressAt { .. } => (HelperKind::SemanticEntry, PRESS_TIMEOUT),
            Query::Snapshot { limits, .. } => (HelperKind::SemanticSnapshot, limits.timeout),
        };
        let mut config = HelperConfig::new(kind, self.executable.clone(), MAX_REQUEST, MAX_REPLY);
        config.args.push(HELPER_ARG.into());
        config.timeout = timeout;
        let helper = OsSupervisor.spawn(config, CancellationToken::new()).await?;
        if let Query::Snapshot { limits, .. } = &mut query {
            // Leave room for the bounded reply before the supervisor's hard stop.
            let remaining = timeout.saturating_sub(started.elapsed());
            limits.timeout = remaining - remaining / 10;
        }
        let request = serde_json::to_vec(&query).map_err(|_| HelperError::Io)?;
        // A conservative local sampling epoch just before handoff. The child
        // measures only its own elapsed time. Never compare process Instants.
        let base_us = self.clock_origin.elapsed().as_micros() as u64;
        helper.send(request).await?;
        let bytes = helper.receive().await?;
        let (offset_us, reply): (u64, Reply) =
            serde_json::from_slice(&bytes).map_err(|_| HelperError::Io)?;
        Ok((base_us.saturating_add(offset_us), reply))
    }
}

impl SemanticProvider for Client {
    fn snapshot<'a>(
        &'a self,
        binding: SurfaceBindingRef,
        topology_revision: u64,
        excluded_apps: &'a [String],
        limits: SnapshotLimits,
    ) -> BoxFuture<'a, Result<SemanticSnapshot, DesktopError>> {
        Box::pin(async move {
            let (sampled_mono_us, reply) = self
                .query(Query::Snapshot {
                    binding,
                    topology_revision,
                    excluded_apps: excluded_apps.to_vec(),
                    limits,
                })
                .await?;
            match reply {
                Reply::Snapshot(mut sample) => {
                    sample.sampled_mono_us = sampled_mono_us;
                    Ok(sample)
                }
                Reply::Unavailable(reason) => Err(DesktopError::Unavailable(format!(
                    "UIA snapshot: {reason:?}"
                ))),
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn focused_entry(&self) -> BoxFuture<'_, Result<EntryEvidence, DesktopError>> {
        Box::pin(async move {
            let (sampled_mono_us, reply) = self.query(Query::FocusedEntry).await?;
            reply.into_entry(sampled_mono_us)
        })
    }

    fn focused_input(&self) -> BoxFuture<'_, Result<Option<FocusedInput>, DesktopError>> {
        Box::pin(async move {
            match self.query(Query::FocusedInput).await? {
                (_, Reply::Input(field)) => Ok(field),
                (_, Reply::Unavailable(_)) => Ok(None),
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn document_control(&self, (x, y): (i32, i32)) -> BoxFuture<'_, Result<bool, DesktopError>> {
        Box::pin(async move {
            match self.query(Query::DocumentControl(x, y)).await? {
                (_, Reply::DocumentControl(live)) => Ok(live),
                (_, Reply::Unavailable(_)) => Ok(false),
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn label_at(&self, (x, y): (i32, i32)) -> BoxFuture<'_, Result<Option<String>, DesktopError>> {
        Box::pin(async move {
            match self.query(Query::LabelAt(x, y)).await? {
                (_, Reply::Label(label)) => Ok(label),
                // The reason is a fixed code. It names no window or control.
                (_, Reply::Unavailable(reason)) => {
                    Err(DesktopError::Unavailable(format!("UIA label: {reason:?}")))
                }
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn element_box<'a>(
        &'a self,
        drawn: Rect,
        name: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<(Rect, bool)>, DesktopError>> {
        Box::pin(async move {
            let name = name.map(str::to_owned);
            match self.query(Query::ElementBox { drawn, name }).await? {
                (_, Reply::ElementBox(place)) => Ok(place),
                (_, Reply::Unavailable(reason)) => {
                    Err(DesktopError::Unavailable(format!("UIA place: {reason:?}")))
                }
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn focused_dialog(&self) -> BoxFuture<'_, Result<Option<FocusedDialog>, DesktopError>> {
        Box::pin(self.dialog(Query::FocusedDialog))
    }

    fn dialog_at(
        &self,
        (x, y): (i32, i32),
    ) -> BoxFuture<'_, Result<Option<FocusedDialog>, DesktopError>> {
        Box::pin(self.dialog(Query::DialogAt(x, y)))
    }

    fn focus_kind(&self) -> BoxFuture<'_, Result<FocusKind, DesktopError>> {
        Box::pin(async move {
            match self.query(Query::FocusKind).await? {
                (_, Reply::Focus(kind)) => Ok(kind),
                (_, Reply::Unavailable(reason)) => {
                    Err(DesktopError::Unavailable(format!("UIA focus: {reason:?}")))
                }
                _ => Err(transport_error(HelperError::Io)),
            }
        })
    }

    fn press_at(
        &self,
        point: (i32, i32),
        window: usize,
    ) -> BoxFuture<'_, Result<bool, DesktopError>> {
        Box::pin(async move {
            match self.exchange(Query::PressAt { point, window }).await {
                Ok((_, Reply::Pressed(Some(pressed)))) => Ok(pressed),
                Ok((_, Reply::Unavailable(_))) => Ok(false),
                // Nothing ran yet.
                Err(HelperError::ContainmentUnavailable) => Ok(false),
                // Pressing again could be worse than a press that got lost, so
                // the step fails and the Brain looks at the screen first.
                Ok(_) | Err(_) => Err(DesktopError::Unconfirmed),
            }
        })
    }
}

/// Call before CLI parsing, settings or runtime startup. Return the exit code
/// immediately for a helper, otherwise register this executable for the session.
#[cfg(windows)]
pub fn try_run_helper() -> Option<ExitCode> {
    if !std::env::args_os().skip(1).eq([HELPER_ARG]) {
        let _ = HELPER_EXE.set(std::env::current_exe().ok()?);
        return None;
    }
    Some(
        match serve(io::stdin().lock(), io::stdout().lock(), native::query) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
    )
}

fn serve(
    input: impl BufRead,
    mut output: impl Write,
    run: impl FnOnce(Query) -> (u64, Reply),
) -> io::Result<()> {
    let mut line = Vec::new();
    input
        .take((MAX_REQUEST + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let reply = run(serde_json::from_slice(&line)?);
    serde_json::to_writer(&mut output, &reply)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn middle(r: Rect) -> (i32, i32) {
    (
        r.x.saturating_add_unsigned(r.width / 2),
        r.y.saturating_add_unsigned(r.height / 2),
    )
}

/// The candidate whose four edges are nearest to those of the drawn box. This
/// prefers a text of the right size to the row or the window that holds it.
fn closest(drawn: Rect, candidates: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    let edges = |r: Rect| {
        let (x, y) = (i64::from(r.x), i64::from(r.y));
        [x, y, x + i64::from(r.width), y + i64::from(r.height)]
    };
    let drawn = edges(drawn);
    candidates.into_iter().min_by_key(|r| {
        let edges = edges(*r).into_iter().zip(drawn);
        edges.map(|(a, b)| (a - b).abs()).sum::<i64>()
    })
}

/// Shared area over combined area.
fn overlap(a: Rect, b: Rect) -> f64 {
    let shared = |a: i32, a_len: u32, b: i32, b_len: u32| {
        let end = (i64::from(a) + i64::from(a_len)).min(i64::from(b) + i64::from(b_len));
        (end - i64::from(a.max(b))).max(0) as f64
    };
    let both = shared(a.x, a.width, b.x, b.width) * shared(a.y, a.height, b.y, b.height);
    let area = |r: Rect| f64::from(r.width) * f64::from(r.height);
    both / (area(a) + area(b) - both)
}

/// Unknown protection is an opaque leaf. Never ask the provider for a
/// potentially private name, even temporarily, before establishing clearance.
fn push_node(
    builder: &mut SnapshotBuilder,
    id: u32,
    parent: Option<u32>,
    password: Result<bool, EntryReason>,
    describe: impl FnOnce(&mut SnapshotBuilder) -> (String, Option<String>, Option<Rect>),
) -> bool {
    let (state, (role, name, bounds)) = match password {
        Ok(false) if builder.can_continue() => (EntryState::Clear, describe(builder)),
        Ok(true) => (EntryState::Protected, ("password".into(), None, None)),
        _ => (EntryState::Unavailable, ("unknown".into(), None, None)),
    };
    builder.push(
        SemanticNode {
            id,
            parent,
            role,
            name,
            bounds,
            protected: false,
        },
        state,
    ) && state == EntryState::Clear
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::desktop::win32;
    use windows::Win32::{
        Foundation::{E_ACCESSDENIED, HWND, POINT},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Variant::{VARIANT, VT_BOOL},
        },
        UI::Accessibility::{
            CUIAutomation, ExpandCollapseState_Collapsed, IUIAutomation, IUIAutomationCondition,
            IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
            IUIAutomationSelectionItemPattern, IUIAutomationTextPattern,
            IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
            PropertyConditionFlags, PropertyConditionFlags_IgnoreCase,
            PropertyConditionFlags_MatchSubstring, TreeScope_Descendants, TreeScope_Subtree,
            UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_CheckBoxControlTypeId,
            UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DataItemControlTypeId,
            UIA_DocumentControlTypeId, UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION,
            UIA_E_NOTSUPPORTED, UIA_EditControlTypeId, UIA_ExpandCollapsePatternId,
            UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_HyperlinkControlTypeId,
            UIA_InvokePatternId, UIA_IsDialogPropertyId, UIA_IsPasswordPropertyId,
            UIA_IsReadOnlyAttributeId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
            UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PATTERN_ID,
            UIA_PROPERTY_ID, UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId,
            UIA_SelectionItemPatternId, UIA_SliderControlTypeId, UIA_SplitButtonControlTypeId,
            UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TextEditPatternId,
            UIA_TextPatternId, UIA_TogglePatternId, UIA_ToolTipControlTypeId,
            UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
        },
    };

    fn reason(error: windows::core::Error) -> EntryReason {
        match error.code() {
            E_ACCESSDENIED => EntryReason::AccessDenied,
            code if code.0 as u32 == UIA_E_NOTSUPPORTED => EntryReason::Unsupported,
            _ => EntryReason::QueryFailed,
        }
    }

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    pub(super) fn query(request: Query) -> (u64, Reply) {
        let started = Instant::now();
        // All COM references die on this thread before CoUninitialize.
        if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            return (0, Reply::Unavailable(reason(error)));
        }
        let _apartment = Apartment;
        let uia: IUIAutomation =
            match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
                Ok(uia) => uia,
                Err(error) => return (0, Reply::Unavailable(reason(error))),
            };
        let sampled = started.elapsed().as_micros() as u64;
        let reply = match request {
            Query::FocusedEntry => settled(|| focused_entry(&uia)).or_else(classic_entry),
            Query::FocusedInput => focused_input(&uia),
            Query::FocusKind => focus_kind(&uia),
            Query::FocusedDialog => dialog_or_menu(&uia),
            Query::DialogAt(x, y) => {
                let point = POINT { x, y };
                dialog_at(&uia, point)
            }
            Query::LabelAt(x, y) => label_at(&uia, POINT { x, y }),
            Query::DocumentControl(x, y) => document_control(&uia, POINT { x, y }),
            Query::ElementBox { drawn, name } => element_box(&uia, drawn, name.as_deref()),
            Query::PressAt {
                point: (x, y),
                window,
            } => press_at(&uia, POINT { x, y }, window),
            Query::Snapshot {
                binding,
                topology_revision,
                excluded_apps,
                limits,
            } => snapshot(
                &uia,
                started,
                binding,
                topology_revision,
                &excluded_apps,
                limits,
            ),
        };
        (sampled, reply.unwrap_or_else(Reply::Unavailable))
    }

    fn snapshot(
        uia: &IUIAutomation,
        started: Instant,
        binding: SurfaceBindingRef,
        revision: u64,
        excluded_apps: &[String],
        mut limits: SnapshotLimits,
    ) -> Result<Reply, EntryReason> {
        let (hwnd, window) = win32::foreground_identity().ok_or(EntryReason::NoValue)?;
        if win32::excluded_class(hwnd, excluded_apps) {
            return Err(EntryReason::Excluded);
        }
        // Bound the JSON record even with worst-case escaping.
        limits.nodes = limits.nodes.min(4096);
        limits.string_bytes = limits.string_bytes.min(128 * 1024);
        limits.timeout = limits.timeout.saturating_sub(started.elapsed());
        let mut builder = SnapshotBuilder::new(
            binding,
            revision,
            window.clone(),
            excluded_apps,
            limits,
            started,
        )
        .map_err(|_| EntryReason::Excluded)?;
        if builder.can_continue() {
            let root = unsafe { uia.ElementFromHandle(HWND(hwnd)) }.map_err(reason)?;
            if builder.can_continue() {
                let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
                traverse(uia, &walker, root, &mut builder);
            }
        }
        if !same_foreground(&window) {
            return Err(EntryReason::FocusChanged);
        }
        Ok(Reply::Snapshot(builder.finish()))
    }

    fn same_foreground(expected: &WindowIdentity) -> bool {
        win32::foreground_identity().is_some_and(|(_, now)| now == *expected)
    }

    fn boolean(
        uia: &IUIAutomation,
        element: &IUIAutomationElement,
        property: UIA_PROPERTY_ID,
        mut budget: impl FnMut() -> bool,
    ) -> Result<bool, EntryReason> {
        if !budget() {
            return Err(EntryReason::Timeout);
        }
        // ignoreDefaultValue must be true. Otherwise unsupported IsPassword
        // can be indistinguishable from a provider-supplied false.
        let value = unsafe { element.GetCurrentPropertyValueEx(property, true) }.map_err(reason)?;
        if !budget() {
            return Err(EntryReason::Timeout);
        }
        checked_boolean(uia, &value)
    }

    fn checked_boolean(uia: &IUIAutomation, value: &VARIANT) -> Result<bool, EntryReason> {
        if unsafe { uia.CheckNotSupported(value) }
            .map_err(reason)?
            .as_bool()
        {
            return Err(EntryReason::Unsupported);
        }
        if value.vt() != VT_BOOL {
            return Err(EntryReason::NoValue);
        }
        bool::try_from(value).map_err(reason)
    }

    fn focused_input(uia: &IUIAutomation) -> Result<Reply, EntryReason> {
        let focus = unsafe { uia.GetFocusedElement() }.map_err(reason)?;
        let protected = boolean(uia, &focus, UIA_IsPasswordPropertyId, || true).unwrap_or_default();
        let kind = unsafe { focus.CurrentControlType() }.map_err(reason)?;
        if !protected
            && ![
                UIA_EditControlTypeId,
                UIA_DocumentControlTypeId,
                UIA_ComboBoxControlTypeId,
            ]
            .contains(&kind)
        {
            return Ok(Reply::Input(None));
        }
        // Without this, a scaled display reports virtualized coordinates.
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let r = unsafe { focus.CurrentBoundingRectangle() }.map_err(reason)?;
        Ok(Reply::Input((r.right > r.left && r.bottom > r.top).then(
            || FocusedInput {
                bounds: Rect {
                    x: r.left,
                    y: r.top,
                    width: r.right.abs_diff(r.left),
                    height: r.bottom.abs_diff(r.top),
                },
                protected,
            },
        )))
    }

    /// Ask again while the focus moves. A browser builds its accessibility tree
    /// on the first question, and until then nothing in it has the focus.
    fn settled<T>(mut look: impl FnMut() -> Result<T, EntryReason>) -> Result<T, EntryReason> {
        const COLD: Duration = Duration::from_millis(800);
        let started = Instant::now();
        loop {
            match look() {
                Err(
                    EntryReason::FocusChanged
                    | EntryReason::NoKeyboardFocus
                    | EntryReason::OtherProgram,
                ) if started.elapsed() < COLD => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }

    #[test]
    fn a_moving_focus_is_asked_again_and_nothing_else_is() {
        let mut answers = vec![
            Ok(1),
            Err(EntryReason::OtherProgram),
            Err(EntryReason::NoKeyboardFocus),
            Err(EntryReason::FocusChanged),
        ];
        assert_eq!(settled(|| answers.pop().unwrap()), Ok(1));
        let mut asked = 0;
        let refused: Result<(), _> = settled(|| {
            asked += 1;
            Err(EntryReason::Unsupported)
        });
        assert_eq!((refused, asked), (Err(EntryReason::Unsupported), 1));
        let moving: Result<(), _> = settled(|| Err(EntryReason::FocusChanged));
        assert_eq!(moving, Err(EntryReason::FocusChanged));
    }

    /// Reads the focus twice: a click just before can still be moving it.
    fn focus_kind(uia: &IUIAutomation) -> Result<Reply, EntryReason> {
        const AGAIN: Duration = Duration::from_millis(200);
        let (_, window) = win32::foreground_identity().ok_or(EntryReason::NoValue)?;
        let look = || {
            let focus = unsafe { uia.GetFocusedElement() }.map_err(reason)?;
            kind_of_focus(uia, &focus, &window).map(|kind| (focus, kind))
        };
        let (focus, kind) = settled(look)?;
        // Only a kind that lets Enter through has to be certain.
        if !matches!(
            kind,
            FocusKind::Page
                | FocusKind::Search
                | FocusKind::ExplorerSearch
                | FocusKind::ExplorerRename
                | FocusKind::ExplorerFolder
                | FocusKind::Text
                | FocusKind::Cell
                | FocusKind::Item
        ) {
            return Ok(Reply::Focus(kind));
        }
        std::thread::sleep(AGAIN);
        let (current, kind) = look()?;
        if !unsafe { uia.CompareElements(&focus, &current) }
            .map_err(reason)?
            .as_bool()
            || !same_foreground(&window)
        {
            return Err(EntryReason::FocusChanged);
        }
        Ok(Reply::Focus(kind))
    }

    fn kind_of_focus(
        uia: &IUIAutomation,
        focus: &IUIAutomationElement,
        window: &WindowIdentity,
    ) -> Result<FocusKind, EntryReason> {
        /// Deeper pages are left to the user.
        const PARENTS: usize = 64;
        /// Editors, by the class of their text area: Notepad, Notepad++, Word and
        /// the formula bar and edited cell of Excel.
        const EDITORS: [&str; 5] = ["RichEditD2DPT", "Scintilla", "_WwG", "EXCEL<", "EXCEL6"];
        // The engine of Chrome, Edge and Electron. Elsewhere Enter can press a
        // default button that does not have the focus. The caller asks about
        // open dialogs.
        let web = |element: &IUIAutomationElement| {
            unsafe { element.CurrentFrameworkId() }
                .map(|id| id == "Chrome")
                .map_err(reason)
        };
        let offers = |id| unsafe { focus.GetCurrentPattern(id) }.is_ok();
        if boolean(uia, focus, UIA_IsPasswordPropertyId, || true)? {
            return Ok(FocusKind::Field);
        }
        if !boolean(uia, focus, UIA_HasKeyboardFocusPropertyId, || true)?
            || Some(unsafe { focus.CurrentProcessId() }.map_err(reason)? as u32)
                != window.process_id
        {
            return Err(EntryReason::FocusChanged);
        }
        let class = unsafe { focus.CurrentClassName() }
            .map_err(reason)?
            .to_string();
        if EDITORS.contains(&class.as_str()) {
            return Ok(FocusKind::Text);
        }
        let kind = unsafe { focus.CurrentControlType() }.map_err(reason)?;
        let pid = unsafe { focus.CurrentProcessId() }.map_err(reason)? as u32;
        // A cell of Excel that is not being edited. Enter moves to the next one.
        if kind == UIA_DataItemControlTypeId && win32::is_excel(pid) {
            return Ok(FocusKind::Cell);
        }
        let web_focus = web(focus)?;
        if kind == UIA_EditControlTypeId || kind == UIA_ComboBoxControlTypeId {
            if win32::explorer_folder_window() {
                return explorer_edit(uia, focus);
            }
            return Ok(if searches(uia, focus, &class, web_focus)? {
                FocusKind::Search
            } else if web_focus {
                FocusKind::Field
            } else {
                FocusKind::Unknown
            });
        }
        if [
            UIA_ButtonControlTypeId,
            UIA_SplitButtonControlTypeId,
            UIA_HyperlinkControlTypeId,
            UIA_MenuItemControlTypeId,
            UIA_ListItemControlTypeId,
            UIA_TreeItemControlTypeId,
            UIA_TabItemControlTypeId,
        ]
        .contains(&kind)
        {
            let name = unsafe { focus.CurrentName() }.map_err(reason)?.to_string();
            // A switch of Windows Settings, or a choice from one of its lists.
            let setting =
                win32::is_settings(pid) && (class == "ComboBoxItem" || offers(UIA_TogglePatternId));
            let row = kind == UIA_ListItemControlTypeId || kind == UIA_TreeItemControlTypeId;
            return Ok(if setting || crate::control::risky_press(&name, row) {
                FocusKind::Risky
            } else if crate::control::routine_press(&name) {
                FocusKind::Item
            } else {
                FocusKind::Control
            });
        }
        if !web_focus {
            return Ok(FocusKind::Unknown);
        }
        if kind == UIA_GroupControlTypeId {
            // An editable element without a role is a group as well. Chrome
            // then leaves out "readonly=true".
            let properties = unsafe { focus.CurrentAriaProperties() }
                .map_err(reason)?
                .to_string();
            if offers(UIA_TextEditPatternId) || !properties.split(';').any(|p| p == "readonly=true")
            {
                return Ok(FocusKind::Field);
            }
            // A plain element that reacts to a click can react to Enter too.
            if [
                UIA_InvokePatternId,
                UIA_TogglePatternId,
                UIA_SelectionItemPatternId,
                UIA_ExpandCollapsePatternId,
            ]
            .into_iter()
            .any(offers)
            {
                return Ok(FocusKind::Control);
            }
        } else if kind == UIA_DocumentControlTypeId {
            // A page or a frame can be one large editor, and only its text
            // says so. Text that is partly editable leaves that open.
            let text: IUIAutomationTextPattern =
                unsafe { focus.GetCurrentPatternAs(UIA_TextPatternId) }.map_err(reason)?;
            let read_only = unsafe {
                text.DocumentRange()
                    .and_then(|range| range.GetAttributeValue(UIA_IsReadOnlyAttributeId))
            }
            .map_err(reason)?;
            if read_only.vt() != VT_BOOL {
                return Ok(FocusKind::Unknown);
            }
            if !bool::try_from(&read_only).map_err(reason)? {
                return Ok(FocusKind::Field);
            }
        } else {
            return Ok(FocusKind::Control);
        }

        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        let mut element = focus.clone();
        let mut page = None;
        for level in 0.. {
            if level > PARENTS {
                return Ok(FocusKind::Unknown);
            }
            if !web(&element)? {
                break;
            }
            if is_dialog(uia, &element)? {
                return Ok(FocusKind::Dialog);
            }
            let role = unsafe { element.CurrentAriaRole() }.map_err(reason)?;
            if role == "textbox" || role == "form" {
                return Ok(FocusKind::Field);
            }
            if unsafe { element.CurrentControlType() }.map_err(reason)? == UIA_DocumentControlTypeId
            {
                page = Some(element.clone());
            }
            match unsafe { walker.GetParentElement(&element) } {
                Ok(parent) => element = parent,
                Err(error) if error.code().is_err() => return Err(reason(error)),
                Err(_) => break,
            }
        }
        let Some(page) = page else {
            return Ok(FocusKind::Unknown);
        };
        Ok(if dialog_open(uia, &page, focus)? {
            FocusKind::Dialog
        } else {
            FocusKind::Page
        })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum ExplorerRole {
        Rename,
        Search,
        Address,
    }

    pub(super) fn explorer_meta_role(meta: &str) -> Option<ExplorerRole> {
        if meta.contains("rename")
            || meta.contains("itemsview")
            || meta.contains("syslistview32")
            || meta.contains("itemnamedisplay")
        {
            Some(ExplorerRole::Rename)
        } else if meta.contains("search") {
            Some(ExplorerRole::Search)
        } else if meta.contains("address")
            || meta.contains("breadcrumb")
            || meta.contains("bandproxy")
        {
            Some(ExplorerRole::Address)
        } else {
            None
        }
    }

    pub(super) fn explorer_address_label(name: &str) -> bool {
        let lower = name.trim().to_lowercase();
        [
            "address bar",
            "thanh địa chỉ",
            "地址栏",
            "位址列",
            "アドレス バー",
            "adressleiste",
            "barre d'adresse",
            "barra de direcciones",
            "адресная строка",
        ]
        .iter()
        .any(|s| lower.contains(s))
            || [
                "address",
                "địa chỉ",
                "地址",
                "位址",
                "アドレス",
                "adresse",
                "dirección",
                "адрес",
            ]
            .iter()
            .any(|s| {
                lower == *s
                    || lower
                        .strip_prefix(s)
                        .is_some_and(|r| r.starts_with([':', '：', ' ']))
            })
    }

    pub(super) fn is_dialog_class(class: &str) -> bool {
        matches!(class, "#32770" | "OperationStatusWindow")
    }

    // Explorer's three editors often have the same class ("Edit"). Walk
    // from the focused field outward. Never return the value over the wire.
    fn explorer_edit(uia: &IUIAutomation, field: &IUIAutomationElement) -> Result<FocusKind, EntryReason> {
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        let mut node = field.clone();
        for depth in 0..12 {
            let role = unsafe { node.CurrentControlType() }.map_err(reason)?;
            if role == UIA_WindowControlTypeId { break }
            let id = unsafe { node.CurrentAutomationId() }.map_err(reason)?.to_string();
            let class = unsafe { node.CurrentClassName() }.map_err(reason)?.to_string();
            let meta = format!("{id} {class}").to_ascii_lowercase();
            if [UIA_ListItemControlTypeId, UIA_DataItemControlTypeId, UIA_TreeItemControlTypeId].contains(&role) {
                return Ok(FocusKind::ExplorerRename);
            }
            if let Some(found) = explorer_meta_role(&meta) {
                return Ok(match found {
                    ExplorerRole::Rename => FocusKind::ExplorerRename,
                    ExplorerRole::Search => FocusKind::ExplorerSearch,
                    ExplorerRole::Address => address_kind(field),
                });
            }
            if depth <= 2 {
                let name = unsafe { node.CurrentName() }.map_err(reason)?.to_string();
                if crate::control::names_a_search(&name) {
                    return Ok(FocusKind::ExplorerSearch);
                }
                if explorer_address_label(&name) {
                    return Ok(address_kind(field));
                }
            }
            let Ok(parent) = (unsafe { walker.GetParentElement(&node) }) else { break };
            node = parent;
        }
        Ok(FocusKind::Unknown)
    }

    fn address_kind(field: &IUIAutomationElement) -> FocusKind {
        let pattern: Result<IUIAutomationValuePattern, _> = unsafe { field.GetCurrentPatternAs(UIA_ValuePatternId) };
        let Ok(value) = pattern.and_then(|v| unsafe { v.CurrentValue() }) else {
            return FocusKind::ExplorerAddress;
        };
        let text = value.to_string();
        // Never probe a share merely to classify a text field. A final separator
        // makes the folder intent explicit and excludes a runnable file.
        if crate::control::folder_path(&text) && text.ends_with('\\') {
            FocusKind::ExplorerFolder
        } else {
            FocusKind::ExplorerAddress
        }
    }

    /// An address bar or a search box, by what it says about itself.
    fn searches(
        uia: &IUIAutomation,
        field: &IUIAutomationElement,
        class: &str,
        web: bool,
    ) -> Result<bool, EntryReason> {
        const PARENTS: usize = 8;
        // The address bar of Chrome and Edge, and that of Firefox.
        let id = unsafe { field.CurrentAutomationId() }
            .map_err(reason)?
            .to_string()
            .to_lowercase();
        if class == "OmniboxViewViews" || id == "urlbar-input" {
            return Ok(true);
        }
        let name = unsafe { field.CurrentName() }.map_err(reason)?.to_string();
        let mut found = id.contains("search") || crate::control::names_a_search(&name);
        if !found && web {
            let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
            let mut element = field.clone();
            for _ in 0..PARENTS {
                let role = unsafe { element.CurrentAriaRole() }.map_err(reason)?;
                if role == "searchbox" || role == "search" {
                    found = true;
                    break;
                }
                match unsafe { walker.GetParentElement(&element) } {
                    Ok(parent) => element = parent,
                    Err(_) => break,
                }
            }
        }
        if !found || web {
            return Ok(found);
        }
        // The Start menu also runs a command that is typed into its search box.
        let value: IUIAutomationValuePattern =
            unsafe { field.GetCurrentPatternAs(UIA_ValuePatternId) }.map_err(reason)?;
        let text = unsafe { value.CurrentValue() }.map_err(reason)?.to_string();
        Ok(!crate::control::runs_command(&text))
    }

    /// A dialog can listen for Enter without holding the focus. Some pages call
    /// their side panels dialogs too. Those are inside the area that has the
    /// focus and leave its middle free.
    fn dialog_open(
        uia: &IUIAutomation,
        page: &IUIAutomationElement,
        focus: &IUIAutomationElement,
    ) -> Result<bool, EntryReason> {
        let dialog = unsafe { uia.CreatePropertyCondition(UIA_IsDialogPropertyId, &true.into()) }
            .map_err(reason)?;
        let all = |root: &IUIAutomationElement| {
            let found = unsafe { root.FindAll(TreeScope_Subtree, &dialog) }.map_err(reason)?;
            let count = unsafe { found.Length() }.map_err(reason)?;
            Ok((found, count))
        };
        let (_, on_page) = all(page)?;
        if on_page == 0 {
            return Ok(false);
        }
        let (inside, count) = all(focus)?;
        if count != on_page
            || unsafe { focus.CurrentControlType() }.map_err(reason)? == UIA_DocumentControlTypeId
        {
            return Ok(true);
        }
        let area = unsafe { focus.CurrentBoundingRectangle() }.map_err(reason)?;
        let (x, y) = ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
        for index in 0..count {
            let panel = unsafe {
                inside
                    .GetElement(index)
                    .and_then(|panel| panel.CurrentBoundingRectangle())
            }
            .map_err(reason)?;
            if (panel.left..panel.right).contains(&x) && (panel.top..panel.bottom).contains(&y) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn dialog_or_menu(uia: &IUIAutomation) -> Result<Reply, EntryReason> {
        let menu = open_menus(uia);
        let dialog = focused_dialog(uia);
        if menu.is_empty() {
            return dialog;
        }
        let dialog = match dialog {
            Ok(Reply::Dialog(Some(dialog))) => dialog,
            _ => FocusedDialog::default(),
        };
        Ok(Reply::Dialog(Some(FocusedDialog { menu, ..dialog })))
    }

    /// The items of every open menu. A menu that cannot be read counts as one
    /// item without a name. So does any other small window that cannot be read,
    /// unless the keys go to a text field.
    fn open_menus(uia: &IUIAutomation) -> Vec<MenuItem> {
        let mut items = Vec::new();
        for (window, known) in win32::menu_windows() {
            let window = HWND(window);
            let read = unsafe { uia.ElementFromHandle(window) }
                .map_err(reason)
                .and_then(|root| {
                    let menu = known || contains(uia, &root, UIA_MenuControlTypeId)?;
                    let found = if menu {
                        menu_items(uia, &root)?
                    } else {
                        Vec::new()
                    };
                    // A tooltip or a list is no menu.
                    let clear = !menu
                        || !found.is_empty()
                        || contains(uia, &root, UIA_ToolTipControlTypeId)?;
                    Ok((found, clear))
                });
            let unread = match read {
                Ok((found, clear)) => {
                    items.extend(found);
                    !clear
                }
                // It can have closed in the meantime.
                Err(_) => win32::is_visible(window.0),
            };
            if unread && (win32::is_classic_menu(window.0) || !typing_in_a_field(uia)) {
                items.push(MenuItem::default());
            }
        }
        if items.is_empty() {
            items = focused_menu(uia);
        }
        items
    }

    /// Some apps, and web pages, draw a menu inside their main window.
    fn focused_menu(uia: &IUIAutomation) -> Vec<MenuItem> {
        let Ok(focus) = (unsafe { uia.GetFocusedElement() }) else {
            return Vec::new();
        };
        let menu = match unsafe { focus.CurrentControlType() } {
            Ok(kind) if kind == UIA_MenuControlTypeId => Ok(focus),
            Ok(kind) if kind == UIA_MenuItemControlTypeId => unsafe {
                uia.ControlViewWalker()
                    .and_then(|walker| walker.GetParentElement(&focus))
            },
            _ => return Vec::new(),
        };
        menu.map_err(reason)
            .and_then(|menu| menu_items(uia, &menu))
            .ok()
            .filter(|items| !items.is_empty())
            .unwrap_or_else(|| vec![MenuItem::default()])
    }

    fn of_type(
        uia: &IUIAutomation,
        kind: UIA_CONTROLTYPE_ID,
    ) -> Result<IUIAutomationCondition, EntryReason> {
        unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0)) }
            .map_err(reason)
    }

    fn contains(
        uia: &IUIAutomation,
        root: &IUIAutomationElement,
        kind: UIA_CONTROLTYPE_ID,
    ) -> Result<bool, EntryReason> {
        match unsafe { root.FindFirst(TreeScope_Subtree, &of_type(uia, kind)?) } {
            Ok(_) => Ok(true),
            // No match is an empty result with a success code.
            Err(error) if error.code().is_ok() => Ok(false),
            Err(error) => Err(reason(error)),
        }
    }

    fn menu_items(
        uia: &IUIAutomation,
        root: &IUIAutomationElement,
    ) -> Result<Vec<MenuItem>, EntryReason> {
        const ITEMS: i32 = 128;
        const NAME_UNITS: usize = 200;
        let kind = of_type(uia, UIA_MenuItemControlTypeId)?;
        let found = unsafe { root.FindAll(TreeScope_Subtree, &kind) }.map_err(reason)?;
        let count = unsafe { found.Length() }.map_err(reason)?;
        let mut items = Vec::new();
        for index in 0..count.min(ITEMS) {
            let item = unsafe { found.GetElement(index) }.map_err(reason)?;
            let name = unsafe { item.CurrentName() }.map_err(reason)?;
            let key = unsafe { item.CurrentAccessKey() }
                .map(|key| key.to_string())
                .unwrap_or_default();
            items.push(MenuItem {
                name: String::from_utf16_lossy(&name[..name.len().min(NAME_UNITS)]),
                // Such as "u" or "Alt+F, S".
                key: key.to_lowercase().chars().rfind(|c| c.is_alphanumeric()),
            });
        }
        if count > ITEMS {
            items.push(MenuItem::default());
        }
        Ok(items)
    }

    fn typing_in_a_field(uia: &IUIAutomation) -> bool {
        unsafe { uia.GetFocusedElement() }.is_ok_and(|focus| {
            unsafe { focus.CurrentControlType() }.is_ok_and(|kind| {
                kind == UIA_EditControlTypeId || kind == UIA_ComboBoxControlTypeId
            }) || unsafe { focus.GetCurrentPattern(UIA_TextEditPatternId) }.is_ok()
        })
    }

    /// What the dialog around the keyboard focus says. A main window is none,
    /// so a list of mails that mentions deleting something does not count.
    fn focused_dialog(uia: &IUIAutomation) -> Result<Reply, EntryReason> {
        let (_, window) = win32::foreground_identity().ok_or(EntryReason::NoValue)?;
        let focus = unsafe { uia.GetFocusedElement() }.map_err(reason)?;
        if Some(unsafe { focus.CurrentProcessId() }.map_err(reason)? as u32) != window.process_id {
            return Err(EntryReason::FocusChanged);
        }
        let result = enclosing_dialog(uia, &focus)?;
        if !same_foreground(&window) {
            return Err(EntryReason::FocusChanged);
        }
        Ok(result)
    }

    fn dialog_at(uia: &IUIAutomation, point: POINT) -> Result<Reply, EntryReason> {
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let hit = unsafe { uia.ElementFromPoint(point) }.map_err(reason)?;
        let dialog = enclosing_dialog(uia, &hit)?;
        if matches!(dialog, Reply::Dialog(None)) {
            // Some providers expose the button outside the dialog subtree.
            return dialog_or_menu(uia);
        }
        Ok(dialog)
    }

    fn enclosing_dialog(
        uia: &IUIAutomation,
        focus: &IUIAutomationElement,
    ) -> Result<Reply, EntryReason> {
        const PARENTS: usize = 64;
        const TEXTS: i32 = 32;
        const TEXT_UNITS: usize = 400;
        let name = |element: &IUIAutomationElement| {
            let name = unsafe { element.CurrentName() }.map_err(reason)?;
            Ok(String::from_utf16_lossy(
                &name[..name.len().min(TEXT_UNITS)],
            ))
        };
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        let mut dialog = focus.clone();
        let mut level = 0;
        while !is_dialog(uia, &dialog)? {
            level += 1;
            match unsafe { walker.GetParentElement(&dialog) } {
                Ok(parent) if level <= PARENTS => dialog = parent,
                _ => return Ok(Reply::Dialog(None)),
            }
        }
        let kind = unsafe { focus.CurrentControlType() }.map_err(reason)?;
        let field = [
            UIA_EditControlTypeId,
            UIA_DocumentControlTypeId,
            UIA_ComboBoxControlTypeId,
        ]
        .contains(&kind)
            || unsafe { focus.GetCurrentPattern(UIA_TextEditPatternId) }.is_ok()
            || boolean(uia, focus, UIA_IsPasswordPropertyId, || true).unwrap_or_default();
        let condition = unsafe {
            uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_TextControlTypeId.0),
            )
        }
        .map_err(reason)?;
        let found = unsafe { dialog.FindAll(TreeScope_Subtree, &condition) }.map_err(reason)?;
        let mut texts = vec![name(&dialog)?];
        for index in 0..unsafe { found.Length() }.map_err(reason)?.min(TEXTS) {
            texts.push(name(&unsafe { found.GetElement(index) }.map_err(reason)?)?);
        }
        Ok(Reply::Dialog(Some(FocusedDialog {
            text: texts.join("\n"),
            focus: if field { None } else { Some(name(focus)?) },
            field,
            menu: Vec::new(),
        })))
    }

    fn is_dialog(uia: &IUIAutomation, element: &IUIAutomationElement) -> Result<bool, EntryReason> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
        if boolean(uia, element, UIA_IsDialogPropertyId, || true).unwrap_or_default()
            || unsafe { element.CurrentAriaRole() }
                .is_ok_and(|role| role == "dialog" || role == "alertdialog")
        {
            return Ok(true);
        }
        if unsafe { element.CurrentControlType() }.map_err(reason)? != UIA_WindowControlTypeId {
            return Ok(false);
        }
        // Office draws its own dialogs. Windows Explorer copy/interrupted-action
        // errors use unowned OperationStatusWindow.
        let window = unsafe { element.CurrentNativeWindowHandle() }.map_err(reason)?;
        Ok(
            unsafe { element.CurrentClassName() }.is_ok_and(|name| is_dialog_class(&name.to_string()))
                || (!window.is_invalid() && !unsafe { GetWindow(window.0, GW_OWNER) }.is_null()),
        )
    }

    fn visible_bounds(element: &IUIAutomationElement) -> Option<Rect> {
        if unsafe { element.CurrentIsOffscreen() }.ok()?.as_bool() {
            return None;
        }
        let r = unsafe { element.CurrentBoundingRectangle() }.ok()?;
        (r.left < r.right && r.top < r.bottom).then(|| Rect {
            x: r.left,
            y: r.top,
            width: r.right.abs_diff(r.left),
            height: r.bottom.abs_diff(r.top),
        })
    }

    fn named_box(
        uia: &IUIAutomation,
        root: &IUIAutomationElement,
        drawn: Rect,
        name: &str,
    ) -> Result<Option<Rect>, EntryReason> {
        const MATCHES: i32 = 64;
        let (x, y) = middle(drawn);
        let window = visible_bounds(root).ok_or(EntryReason::NoValue)?;
        let named = unsafe {
            uia.CreatePropertyConditionEx(
                UIA_NamePropertyId,
                &VARIANT::from(name),
                PropertyConditionFlags(
                    PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
                ),
            )
        }
        .map_err(reason)?;
        let found = unsafe { root.FindAll(TreeScope_Descendants, &named) }.map_err(reason)?;
        let count = unsafe { found.Length() }.map_err(reason)?.min(MATCHES);
        // The same text far away is another item.
        let reach = window.width.max(window.height) / 4;
        let near = (0..count)
            .filter_map(|i| visible_bounds(&unsafe { found.GetElement(i) }.ok()?))
            .filter(|r| {
                let at = middle(*r);
                window.contains(at.0, at.1)
                    && at.0.abs_diff(x) <= reach
                    && at.1.abs_diff(y) <= reach
            });
        Ok(closest(drawn, near))
    }

    /// A model names an item better than it measures it. No text is read here:
    /// Windows compares the names, and only a place goes back.
    fn element_box(
        uia: &IUIAutomation,
        drawn: Rect,
        name: Option<&str>,
    ) -> Result<Reply, EntryReason> {
        const PARENTS: usize = 4;
        /// Without a matching text, the box must mostly cover the item already.
        const COVERED: f64 = 0.4;
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let (x, y) = middle(drawn);
        if let Some(name) = name
            && let Some((hwnd, _)) = win32::foreground_identity()
        {
            let root = unsafe { uia.ElementFromHandle(HWND(hwnd)) }.map_err(reason)?;
            if let Some(place) = named_box(uia, &root, drawn, name)? {
                return Ok(Reply::ElementBox(Some((place, true))));
            }
        }
        let mut element = unsafe { uia.ElementFromPoint(POINT { x, y }) }.map_err(reason)?;
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        let mut under: Vec<_> = visible_bounds(&element).into_iter().collect();
        for _ in 0..PARENTS {
            let Ok(parent) = (unsafe { walker.GetParentElement(&element) }) else {
                break;
            };
            element = parent;
            under.extend(visible_bounds(&element));
        }
        let place = closest(drawn, under).filter(|place| overlap(drawn, *place) >= COVERED);
        Ok(Reply::ElementBox(place.map(|place| (place, false))))
    }

    /// The name of the element at the point and of the button that contains it:
    /// the point often hits the icon or the text inside a button.
    /// A caption or a picture inside a document can look exactly like a button.
    /// Only a live, enabled widget (including an actual PDF link) is actionable.
    fn document_control(uia: &IUIAutomation, point: POINT) -> Result<Reply, EntryReason> {
        use windows::Win32::UI::Accessibility::{UIA_ScrollBarControlTypeId, UIA_ThumbControlTypeId};
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let mut node = unsafe { uia.ElementFromPoint(point) }.map_err(reason)?;
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        for _ in 0..8 {
            let kind = unsafe { node.CurrentControlType() }.map_err(reason)?;
            if [UIA_DocumentControlTypeId, UIA_WindowControlTypeId].contains(&kind) {
                break;
            }
            if [UIA_ButtonControlTypeId, UIA_SplitButtonControlTypeId,
                UIA_EditControlTypeId, UIA_ComboBoxControlTypeId, UIA_CheckBoxControlTypeId,
                UIA_RadioButtonControlTypeId, UIA_HyperlinkControlTypeId, UIA_MenuItemControlTypeId,
                UIA_TabItemControlTypeId, UIA_ListItemControlTypeId, UIA_TreeItemControlTypeId,
                UIA_SliderControlTypeId, UIA_ScrollBarControlTypeId, UIA_ThumbControlTypeId,
            ].contains(&kind) {
                let enabled = unsafe { node.CurrentIsEnabled() }.map_err(reason)?.as_bool();
                let visible = !unsafe { node.CurrentIsOffscreen() }.map_err(reason)?.as_bool();
                let inside = visible_bounds(&node).is_some_and(|b| b.contains(point.x, point.y));
                return Ok(Reply::DocumentControl(enabled && visible && inside));
            }
            let Ok(parent) = (unsafe { walker.GetParentElement(&node) }) else { break };
            node = parent;
        }
        Ok(Reply::DocumentControl(false))
    }

    fn label_at(uia: &IUIAutomation, point: POINT) -> Result<Reply, EntryReason> {
        const PARENTS: usize = 4;
        /// Longer text is content, such as a paragraph or a row of a mail list.
        const LABEL_UNITS: usize = 60;
        const BUTTON_UNITS: usize = 1024;
        // Without this, a scaled display hits another control.
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let mut element = unsafe { uia.ElementFromPoint(point) }.map_err(reason)?;
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        let mut names = Vec::new();
        for level in 0..=PARENTS {
            let kind = unsafe { element.CurrentControlType() }.map_err(reason)?;
            // Their names can hold what the person typed.
            if [
                UIA_EditControlTypeId,
                UIA_DocumentControlTypeId,
                UIA_ComboBoxControlTypeId,
            ]
            .contains(&kind)
            {
                break;
            }
            let button = [
                UIA_ButtonControlTypeId,
                UIA_SplitButtonControlTypeId,
                UIA_MenuItemControlTypeId,
                UIA_HyperlinkControlTypeId,
            ]
            .contains(&kind);
            if (button || level == 0)
                && !boolean(uia, &element, UIA_IsPasswordPropertyId, || true).unwrap_or_default()
            {
                let name = unsafe { element.CurrentName() }.map_err(reason)?;
                if !name.is_empty() && (button || name.len() <= LABEL_UNITS) {
                    names.push(String::from_utf16_lossy(
                        &name[..name.len().min(BUTTON_UNITS)],
                    ));
                }
            }
            if kind == UIA_TabItemControlTypeId {
                names.push(LABEL_TAB.into());
                break;
            }
            if ([
                UIA_CheckBoxControlTypeId,
                UIA_RadioButtonControlTypeId,
                UIA_SliderControlTypeId,
            ]
            .contains(&kind)
                || (kind == UIA_ListItemControlTypeId
                    && unsafe { element.CurrentClassName() }.map_err(reason)? == "ComboBoxItem")
                || (kind == UIA_ButtonControlTypeId
                    && unsafe { element.GetCurrentPattern(UIA_TogglePatternId) }.is_ok()))
                && win32::is_settings(unsafe { element.CurrentProcessId() }.map_err(reason)? as u32)
            {
                names.push(LABEL_SETTING.into());
                break;
            }
            if button {
                if in_tab(&walker, &element)?
                    || (kind == UIA_ButtonControlTypeId && win32::close_corner((point.x, point.y)))
                {
                    names.push(LABEL_CLOSES.into());
                }
                break;
            }
            match unsafe { walker.GetParentElement(&element) } {
                Ok(parent) => element = parent,
                Err(_) => break,
            }
        }
        Ok(Reply::Label((!names.is_empty()).then(|| names.join("\n"))))
    }

    /// Whether this button is part of a tab.
    fn in_tab(
        walker: &IUIAutomationTreeWalker,
        button: &IUIAutomationElement,
    ) -> Result<bool, EntryReason> {
        const PARENTS: usize = 3;
        let mut element = button.clone();
        for _ in 0..PARENTS {
            match unsafe { walker.GetParentElement(&element) } {
                Ok(parent) => element = parent,
                Err(_) => return Ok(false),
            }
            if unsafe { element.CurrentControlType() }.map_err(reason)? == UIA_TabItemControlTypeId
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Do what a left click on a simple control does. Anything where the exact
    /// point matters, or where a click could mean something else, is left alone.
    fn press_at(uia: &IUIAutomation, point: POINT, window: usize) -> Result<Reply, EntryReason> {
        const PARENTS: usize = 4;
        let _pixels = win32::gdi::PhysicalPixels::enter().map_err(|_| EntryReason::QueryFailed)?;
        let hit = unsafe {
            use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
            let (x, y) = (point.x, point.y);
            GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT)
        };
        if hit as usize != window {
            return Err(EntryReason::FocusChanged);
        }
        let mut element = unsafe { uia.ElementFromPoint(point) }.map_err(reason)?;
        let walker = unsafe { uia.RawViewWalker() }.map_err(reason)?;
        for _ in 0..=PARENTS {
            let kind = unsafe { element.CurrentControlType() }.map_err(reason)?;
            if let Some(press) = press_of(&element, kind) {
                let enabled = unsafe { element.CurrentIsEnabled() }.map_err(reason)?;
                if !enabled.as_bool() {
                    return Ok(Reply::Pressed(Some(false)));
                }
                // Only these say that nothing happened. A press that closes its
                // own window can report another error.
                let refused = [
                    UIA_E_ELEMENTNOTENABLED,
                    UIA_E_INVALIDOPERATION,
                    UIA_E_NOTSUPPORTED,
                ];
                let pressed = match press() {
                    Ok(()) => Some(true),
                    Err(error) if refused.contains(&(error.code().0 as u32)) => Some(false),
                    Err(_) => None,
                };
                return Ok(Reply::Pressed(pressed));
            }
            // These hold other controls, so a click there is not for a parent.
            if [
                UIA_WindowControlTypeId,
                UIA_PaneControlTypeId,
                UIA_ListControlTypeId,
                UIA_DocumentControlTypeId,
                UIA_EditControlTypeId,
                UIA_ListItemControlTypeId,
                UIA_SliderControlTypeId,
            ]
            .contains(&kind)
            {
                break;
            }
            match unsafe { walker.GetParentElement(&element) } {
                Ok(parent) => element = parent,
                Err(_) => break,
            }
        }
        Ok(Reply::Pressed(Some(false)))
    }

    type Press = Box<dyn FnOnce() -> windows::core::Result<()>>;

    #[allow(non_upper_case_globals)] // The names of the Windows SDK.
    fn press_of(element: &IUIAutomationElement, kind: UIA_CONTROLTYPE_ID) -> Option<Press> {
        fn pattern<T: windows::core::Interface>(
            element: &IUIAutomationElement,
            id: UIA_PATTERN_ID,
        ) -> Option<T> {
            unsafe { element.GetCurrentPatternAs(id) }.ok()
        }
        let invoke = || {
            pattern::<IUIAutomationInvokePattern>(element, UIA_InvokePatternId)
                .map(|p| Box::new(move || unsafe { p.Invoke() }) as Press)
        };
        let toggle = || {
            pattern::<IUIAutomationTogglePattern>(element, UIA_TogglePatternId)
                .map(|p| Box::new(move || unsafe { p.Toggle() }) as Press)
        };
        let select = || {
            pattern::<IUIAutomationSelectionItemPattern>(element, UIA_SelectionItemPatternId)
                .map(|p| Box::new(move || unsafe { p.Select() }) as Press)
        };
        let expand = || {
            pattern::<IUIAutomationExpandCollapsePattern>(element, UIA_ExpandCollapsePatternId).map(
                |p| {
                    Box::new(move || unsafe {
                        if p.CurrentExpandCollapseState()? == ExpandCollapseState_Collapsed {
                            p.Expand()
                        } else {
                            p.Collapse()
                        }
                    }) as Press
                },
            )
        };
        match kind {
            UIA_ButtonControlTypeId | UIA_HyperlinkControlTypeId => {
                invoke().or_else(toggle).or_else(expand)
            }
            UIA_MenuItemControlTypeId => expand().or_else(toggle).or_else(invoke),
            UIA_CheckBoxControlTypeId => toggle(),
            UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId => select(),
            UIA_ComboBoxControlTypeId => expand(),
            // With an invoke pattern as well, opening may take a double click.
            UIA_ListItemControlTypeId if invoke().is_none() => select(),
            _ => None,
        }
    }

    fn focused_entry(uia: &IUIAutomation) -> Result<Reply, EntryReason> {
        let (_, window) = win32::foreground_identity().ok_or(EntryReason::NoValue)?;
        let focus = unsafe { uia.GetFocusedElement() }.map_err(reason)?;
        let protected = boolean(uia, &focus, UIA_IsPasswordPropertyId, || true)?;
        // Retain a positive finding even if subsequent focus checks would fail.
        if !protected {
            if !boolean(uia, &focus, UIA_HasKeyboardFocusPropertyId, || true)? {
                return Err(EntryReason::NoKeyboardFocus);
            }
            if Some(unsafe { focus.CurrentProcessId() }.map_err(reason)? as u32)
                != window.process_id
            {
                return Err(EntryReason::OtherProgram);
            }
            let current = unsafe { uia.GetFocusedElement() }.map_err(reason)?;
            if !unsafe { uia.CompareElements(&focus, &current) }
                .map_err(reason)?
                .as_bool()
                || !same_foreground(&window)
            {
                return Err(EntryReason::FocusChanged);
            }
        }
        Ok(Reply::Entry { window, protected })
    }

    /// UI Automation can say nothing about the focus, as in the Run box. Keys go
    /// to the window with the focus, so a standard text box answers for itself.
    fn classic_entry(error: EntryReason) -> Result<Reply, EntryReason> {
        if error != EntryReason::Unsupported {
            return Err(error);
        }
        let (_, window) = win32::foreground_identity().ok_or(error)?;
        let protected = win32::focused_password().ok_or(error)?;
        if !same_foreground(&window) {
            return Err(EntryReason::FocusChanged);
        }
        Ok(Reply::Entry { window, protected })
    }

    fn describe(
        element: &IUIAutomationElement,
        builder: &mut SnapshotBuilder,
    ) -> (String, Option<String>, Option<Rect>) {
        // Bound conversion too. One extra UTF-16 unit lets SnapshotBuilder
        // detect an oversized string and truncate it at a UTF-8 boundary.
        let max = builder.limits.string_bytes + 1;
        let text = |s: windows::core::BSTR| String::from_utf16_lossy(&s[..s.len().min(max)]);
        let role = unsafe { element.CurrentLocalizedControlType() }
            .map(text)
            .unwrap_or_default();
        // Some providers put editable text in Name. Skip it for text-entry
        // controls and for controls whose type cannot be established.
        let name = if builder.can_continue()
            && let Ok(kind) = unsafe { element.CurrentControlType() }
            && kind != UIA_EditControlTypeId
            && kind != UIA_DocumentControlTypeId
            && kind != UIA_ComboBoxControlTypeId
            && builder.can_continue()
        {
            unsafe { element.CurrentName() }
                .ok()
                .map(text)
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let bounds = builder
            .can_continue()
            .then(|| unsafe { element.CurrentBoundingRectangle() }.ok())
            .flatten()
            .filter(|r| r.left < r.right && r.top < r.bottom)
            .map(|r| Rect {
                x: r.left,
                y: r.top,
                width: r.right.abs_diff(r.left),
                height: r.bottom.abs_diff(r.top),
            });
        (role, name, bounds)
    }

    fn neighbor(
        builder: &mut SnapshotBuilder,
        read: impl FnOnce() -> windows::core::Result<IUIAutomationElement>,
    ) -> Option<IUIAutomationElement> {
        if !builder.can_continue() {
            return None;
        }
        // A successful null interface (end of this branch) is Error::empty
        // in windows-rs. Actual failing HRESULTs mean incomplete traversal.
        read()
            .inspect_err(|error| builder.snapshot.truncated |= error.code().is_err())
            .ok()
    }

    fn traverse(
        uia: &IUIAutomation,
        walker: &IUIAutomationTreeWalker,
        mut element: IUIAutomationElement,
        builder: &mut SnapshotBuilder,
    ) {
        // Walk the raw tree parent-first. A filtered walker could skip a
        // protected ancestor. Keep only the current path, never a subtree.
        let mut parents: Vec<(IUIAutomationElement, u32)> = Vec::new();
        let mut id = 0;
        while builder.can_continue() {
            id += 1;
            let password = boolean(uia, &element, UIA_IsPasswordPropertyId, || {
                builder.can_continue()
            });
            builder.snapshot.truncated |= password.is_err();
            let parent = parents.last().map(|(_, id)| *id);
            if push_node(builder, id, parent, password, |b| describe(&element, b))
                && let Some(child) =
                    neighbor(builder, || unsafe { walker.GetFirstChildElement(&element) })
            {
                parents.push((element, id));
                element = child;
                continue;
            }
            loop {
                if parents.is_empty() || !builder.can_continue() {
                    return;
                }
                if let Some(next) = neighbor(builder, || unsafe {
                    walker.GetNextSiblingElement(&element)
                }) {
                    element = next;
                    break;
                }
                element = parents.pop().unwrap().0;
            }
        }
    }

    /// Two rows with the same text, as in a list, and one with another text.
    #[test]
    fn a_text_on_the_screen_gives_the_place_of_the_nearest_match() {
        use std::{ptr::null_mut, sync::mpsc};
        use windows_sys::{
            Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
                PostThreadMessageW, WM_QUIT, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_POPUP, WS_VISIBLE,
            },
            core::w,
        };
        const ORIGIN: i32 = 4;
        let row = |y: i32| Rect {
            x: ORIGIN + 20,
            y: ORIGIN + y,
            width: 160,
            height: 20,
        };
        let (ready, window) = mpsc::channel();
        // UI Automation asks the window, so its thread must answer messages.
        let owner = std::thread::spawn(move || unsafe {
            let _pixels = win32::gdi::PhysicalPixels::enter().unwrap();
            let create = |text, style, r: Rect, parent| {
                let window = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    text,
                    style | WS_VISIBLE,
                    r.x,
                    r.y,
                    r.width as i32,
                    r.height as i32,
                    parent,
                    null_mut(),
                    null_mut(),
                    std::ptr::null(),
                );
                assert!(!window.is_null());
                window
            };
            let area = Rect {
                x: ORIGIN,
                y: ORIGIN,
                width: 400,
                height: 300,
            };
            let root = create(w!("Office printer list"), WS_POPUP, area, null_mut());
            for (text, y) in [
                (w!("Office Printer 2"), 40),
                (w!("Office Printer 2"), 200),
                (w!("Scanner"), 70),
            ] {
                let r = Rect { x: 20, y, ..row(y) };
                create(text, WS_CHILD, r, root);
            }
            let thread = windows_sys::Win32::System::Threading::GetCurrentThreadId();
            ready.send((root as usize, thread)).unwrap();
            let mut message: MSG = std::mem::zeroed();
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
            DestroyWindow(root);
        });
        let (root, thread) = window.recv().unwrap();
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        let _apartment = Apartment;
        let _pixels = win32::gdi::PhysicalPixels::enter().unwrap();
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let root = unsafe { uia.ElementFromHandle(HWND(root as *mut _)) }.unwrap();
        // The box is a row too low, on the scanner, and too wide.
        let drawn = Rect {
            y: row(66).y,
            width: 210,
            height: 30,
            ..row(0)
        };
        let find = |name| named_box(&uia, &root, drawn, name);
        let (same, other, none) = (find("office printer"), find("Scanner"), find("Fax"));
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
        owner.join().unwrap();
        assert_eq!(same, Ok(Some(row(40))));
        assert_eq!(other, Ok(Some(row(70))));
        assert_eq!(none, Ok(None));
    }

    #[test]
    fn uia_sentinel_empty_and_coercible_integers_are_not_false() {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        let _apartment = Apartment;
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let unsupported = unsafe { uia.ReservedNotSupportedValue() }.unwrap();
        assert_eq!(
            checked_boolean(&uia, &unsupported.into()),
            Err(EntryReason::Unsupported)
        );
        for value in [VARIANT::default(), VARIANT::from(0i32)] {
            assert_eq!(checked_boolean(&uia, &value), Err(EntryReason::NoValue));
        }
        for value in [false, true] {
            assert_eq!(checked_boolean(&uia, &value.into()), Ok(value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> WindowIdentity {
        WindowIdentity {
            id: "0x42".into(),
            app: Some("editor.exe".into()),
            process_id: Some(7),
            lifetime: None,
        }
    }

    #[test]
    fn a_drawn_box_takes_the_item_of_its_own_size() {
        let r = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let drawn = r(105, 96, 90, 30);
        let (text, row, window) = (r(100, 100, 80, 20), r(0, 90, 900, 40), r(0, 0, 1000, 800));
        assert_eq!(closest(drawn, [window, row, text]), Some(text));
        assert_eq!(closest(drawn, []), None);
        assert!(overlap(drawn, text) > 0.4 && overlap(drawn, row) < 0.4);
        assert_eq!(overlap(text, text), 1.);
        assert_eq!(overlap(text, r(500, 500, 10, 10)), 0.);
    }

    #[test]
    fn unsupported_failed_and_inaccessible_properties_never_verify_clear() {
        for reason in [
            EntryReason::Unsupported,
            EntryReason::AccessDenied,
            EntryReason::NoValue,
            EntryReason::QueryFailed,
            EntryReason::Timeout,
            EntryReason::FocusChanged,
            EntryReason::NoKeyboardFocus,
            EntryReason::OtherProgram,
        ] {
            let result = Reply::Unavailable(reason).into_entry(17).unwrap();
            assert_eq!(result.sample.state, EntryState::Unavailable);
            assert_eq!(result.sample.reason, Some(reason));
        }
        for (protected, expected) in [(true, EntryState::Protected), (false, EntryState::Clear)] {
            let reply = Reply::Entry {
                window: window(),
                protected,
            };
            let entry = reply.into_entry(27).unwrap();
            assert_eq!(entry.window, Some(window()));
            assert_eq!(entry.sample.state, expected);
            assert_eq!(entry.sample.sampled_mono_us, 27);
            assert_eq!(entry.sample.source, EntrySource::Uia);
        }
    }

    #[test]
    fn helper_serves_exactly_one_bounded_line_and_rejects_incomplete_input() {
        let mut input = serde_json::to_vec(&Query::FocusedEntry).unwrap();
        let mut output = Vec::new();
        assert!(serve(input.as_slice(), &mut output, |_| panic!()).is_err());
        let oversized = vec![b' '; MAX_REQUEST + 1];
        assert!(serve(oversized.as_slice(), &mut output, |_| panic!()).is_err());
        input.extend_from_slice(b"\nignored\n");
        serve(input.as_slice(), &mut output, |query| {
            assert!(matches!(query, Query::FocusedEntry));
            (91, Reply::Unavailable(EntryReason::Unsupported))
        })
        .unwrap();
        assert_eq!(output.pop(), Some(b'\n'));
        let (offset, reply): (u64, Reply) = serde_json::from_slice(&output).unwrap();
        assert_eq!(offset, 91);
        assert!(matches!(
            reply,
            Reply::Unavailable(EntryReason::Unsupported)
        ));
        // The unit test harness has no pre-CLI helper dispatcher.
        assert!(provider(Instant::now()).is_none());
    }

    #[test]
    fn snapshot_prunes_before_reading_private_metadata_and_preserves_marker_on_wire() {
        let mut tree = SnapshotBuilder::new(
            SurfaceBindingRef {
                surface_id: 1,
                binding_generation: 2,
            },
            5,
            window(),
            &[],
            SnapshotLimits {
                nodes: 4,
                depth: 2,
                string_bytes: 29,
                timeout: STATELESS_TIMEOUT,
            },
            Instant::now(),
        )
        .unwrap();
        assert!(push_node(&mut tree, 1, None, Ok(false), |_| (
            "form".into(),
            None,
            None
        )));
        for (id, state) in [(2, Ok(true)), (3, Err(EntryReason::Unsupported))] {
            assert!(!push_node(&mut tree, id, Some(1), state, |_| panic!(
                "queried a private name"
            )));
        }
        assert!(!push_node(&mut tree, 4, Some(1), Ok(false), |_| {
            ("button".into(), Some("中文".into()), None)
        }));
        let wire = serde_json::to_vec(&Reply::Snapshot(tree.finish())).unwrap();
        let Reply::Snapshot(sample) = serde_json::from_slice(&wire).unwrap() else {
            panic!()
        };
        assert!(sample.truncated);
        assert!(sample.nodes[1].protected);
        assert!(!sample.nodes[2].protected);
        assert!(sample.nodes[1..3].iter().all(|node| node.name.is_none()));
        assert_eq!(sample.nodes[3].name.as_deref(), Some("中"));
        assert!(Reply::Snapshot(sample).into_entry(1).is_err());
    }

    #[test]
    fn explorer_uia_classifies_win11_address_rename_and_operation_status_dialogs() {
        assert!(native::is_dialog_class("#32770"));
        assert!(native::is_dialog_class("OperationStatusWindow"));
        assert!(!native::is_dialog_class("CabinetWClass"));

        assert_eq!(
            native::explorer_meta_role("system.itemnamedisplay edit"),
            Some(native::ExplorerRole::Rename)
        );
        assert_eq!(
            native::explorer_meta_role("searcheditbox textbox"),
            Some(native::ExplorerRole::Search)
        );
        assert_eq!(
            native::explorer_meta_role("breadcrumbbar toolbar"),
            Some(native::ExplorerRole::Address)
        );

        for label in [
            "Address",
            "Address: D:\\Work",
            "Address Bar",
            "Thanh địa chỉ",
            "Địa chỉ: D:\\",
            "地址栏",
            "アドレス バー",
            "Adressleiste",
        ] {
            assert!(native::explorer_address_label(label), "{label}");
        }
        for other in ["Search Local Disk (D:)", "New folder (2)", "SmartFactory"] {
            assert!(!native::explorer_address_label(other), "{other}");
        }
    }

    /// Open a menu by hand, then run this alone. It only reads.
    #[cfg(windows)]
    #[test]
    #[ignore = "reads the menu that is open on the desktop"]
    fn reads_the_open_menu() {
        let (_, Reply::Dialog(Some(open))) = native::query(Query::FocusedDialog) else {
            panic!("no menu was found");
        };
        for item in &open.menu {
            println!("{:?} {:?}", item.name, item.key);
        }
        assert!(!open.menu.is_empty());
        assert!(open.menu.iter().all(|item| !item.name.is_empty()));
    }
}
