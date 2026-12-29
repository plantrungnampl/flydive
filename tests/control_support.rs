//! In-memory implementations of the core model, desktop, overlay, and audio traits shared by integration suites.
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
};
use std::time::Duration;

use flydive::{
    audio::{AudioBackend, AudioError},
    control::{
        Action, ControlConfig, ControlHandle, ControlStatus, Envelope, Update, start_control,
    },
    desktop::*,
    models::*,
    overlay::*,
};
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use futures::{
    StreamExt,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use image::RgbaImage;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub struct Events<T> {
    tx: UnboundedSender<T>,
    rx: Mutex<Option<UnboundedReceiver<T>>>,
}

impl<T> Default for Events<T> {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded();
        Self {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    }
}

impl<T> Events<T> {
    pub fn push(&self, value: T) {
        self.tx.unbounded_send(value).unwrap();
    }

    pub fn stream(&self) -> UnboundedReceiver<T> {
        self.rx.lock().unwrap().take().unwrap()
    }
}

#[derive(Default)]
pub struct Harness {
    pub preflight: Mutex<VecDeque<CheckResult>>,
    pub probes: Mutex<Vec<Option<(i32, i32)>>>,
    pub preview_surface: FakeOverlay,
    pub retain_card: AtomicBool,
    pub input: Events<InputEvent>,
    pub review_scroll: AtomicU64,
    pub hud: Events<OverlayEvent>,
    pub tokens: Mutex<Vec<CancellationToken>>,
    pub actuator: tokio::sync::Mutex<()>,
    pub preview_gate: tokio::sync::Mutex<()>,
    pub preview_ack: tokio::sync::Mutex<()>,
    pub brains: Mutex<Vec<(Ctx, UnboundedSender<BrainEvent>)>>,
    pub retired: Mutex<Vec<String>>,
    pub brain_inputs: Arc<Mutex<Vec<BrainInput>>>,
    pub goals: Mutex<Vec<MotorGoal>>,
    pub motor_events: Mutex<Option<Vec<MotorEvent>>>,
    pub locations: Mutex<VecDeque<HudTarget>>,
    pub checks: Mutex<Vec<Check>>,
    pub verdict: Mutex<Option<Verdict>>,
    pub capabilities: ModelCapabilities,
    pub microphones: Mutex<Vec<UnboundedSender<Pcm>>>,
    pub speech_tokens: Mutex<Vec<CancellationToken>>,
    pub captures: AtomicU64,
    /// Explicit samples run first. Subsequent captures use the live controls below.
    pub observations: Mutex<VecDeque<Observation>>,
    pub pixel: AtomicU8,
    pub window: AtomicU64,
    pub entry: Option<TextEntryEvidence>,
    pub focused: Option<FocusedInput>,
    /// The accessible name under every point. Empty makes the lookup fail.
    pub label: Mutex<Option<String>>,
    pub labelled: Mutex<Vec<(i32, i32)>>,
    /// What has the keyboard focus. None makes the lookup fail.
    pub focus: Mutex<Option<FocusKind>>,
    pub window_moved: AtomicBool,
    /// Where the item is that a box is drawn around. Empty: the lookup fails.
    pub item: Mutex<Option<Option<Rect>>>,
    /// The names that boxes were looked up by.
    pub looked_up: Mutex<Vec<Option<String>>>,
    /// Screenshots without a window in front, as while Windows changes it.
    pub no_front: AtomicUsize,
    pub run_box: Mutex<Option<flydive::desktop::RunBox>>,
    pub dialog: Mutex<Option<FocusedDialog>>,
    /// Appears with the next action, such as a menu.
    pub next_dialog: Mutex<Option<FocusedDialog>>,
    pub hit_dialog: Mutex<Option<FocusedDialog>>,
    pub fail_dialog: AtomicBool,
    pub fail_capture: AtomicBool,
    /// The app that the next click brings to the front, and the one there now.
    pub opens: Mutex<Option<String>>,
    pub front: Mutex<Option<String>>,
    pub title: Mutex<Option<String>>,
    pub document_control: AtomicBool,
    pub focus_samples: Mutex<VecDeque<FocusKind>>,
    /// A prompt that only the user can answer is on screen.
    pub prompt: AtomicBool,
    /// The target runs as administrator.
    pub elevated: AtomicBool,
    /// The same, for the window that covers everything right of this x.
    pub elevated_right_of: Mutex<Option<i32>>,
    /// Returned once by the next action instead of applying it.
    pub fail_apply: Mutex<Option<DesktopError>>,
    /// Capture works, but nothing can be injected, as on native Wayland today.
    pub capture_only: AtomicBool,
    /// Actions use a pointer of their own, not the user's.
    pub own_pointer: AtomicBool,
    pub stall_capture: AtomicBool,
    pub resume_capture: tokio::sync::Notify,
    pub restore_gate: tokio::sync::Mutex<()>,
    pub stall_prompt: AtomicBool,
    pub stall_canvas: AtomicBool,
    pub pointer_hint: Mutex<Option<flydive::host::PointerHint>>,
    pub pointing_cue: Mutex<Option<NormPoint>>,
    pub notice: Mutex<Option<flydive::i18n::MsgKey>>,
    pub applied: Mutex<Vec<(u64, Primitive)>>,
    pub scenes: Mutex<Vec<Scene>>,
    pub trace: Mutex<Vec<&'static str>>,
    /// Every top-level window. None when the backend cannot list them.
    pub windows: Mutex<Option<Vec<FakeWindow>>>,
    /// Comes to the front with the next `open_url`.
    pub brings: Mutex<Option<FakeWindow>>,
    /// Windows that were asked to close.
    pub closes: Mutex<Vec<String>>,
    /// A window that is asked to close stays open, as with unsaved work.
    pub stays_open: AtomicBool,
}

#[derive(Clone)]
pub struct FakeWindow {
    pub id: u64,
    pub title: &'static str,
    pub process: u32,
    pub visible: bool,
}

impl FakeWindow {
    fn identity(&self) -> WindowIdentity {
        WindowIdentity {
            id: self.id.to_string(),
            app: Some("app.exe".into()),
            process_id: Some(self.process),
            lifetime: Some("start".into()),
        }
    }
}

pub fn config() -> ControlConfig {
    ControlConfig {
        deadband_px: 6.,
        double_escape_window: Duration::from_millis(400),
        review_timeout: Duration::from_secs(10),
        model_timeout: Duration::from_secs(30),
        capture: CaptureRequest::default(),
        ..Default::default()
    }
}

impl Harness {
    pub async fn start(self: &Arc<Self>) -> ControlHandle {
        self.start_with_config(config()).await
    }

    pub async fn start_with_config(self: &Arc<Self>, config: ControlConfig) -> ControlHandle {
        self.start_with_overlay(config, self.clone()).await
    }

    pub async fn start_with_overlay(
        self: &Arc<Self>,
        config: ControlConfig,
        overlay: Arc<dyn Overlay>,
    ) -> ControlHandle {
        start_control(
            config,
            self.clone(),
            overlay,
            Some(self.clone()),
            ModelBundle {
                decider: Arc::new(NoopDecider),
                speech: self.clone(),
                brain: self.clone(),
                motor: self.clone(),
                verify: self.clone(),
                capabilities: self.capabilities,
            },
        )
        .await
        .unwrap()
    }

    pub fn last_review(&self) -> ReviewPrompt {
        self.scenes
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|scene| match &scene.pill {
                PillState::Reviewing(prompt) => Some(prompt.clone()),
                _ => None,
            })
            .expect("review presented")
    }

    pub fn confirm(&self, review_id: u64) {
        self.hud
            .push(OverlayEvent::ConfirmClicked(ReviewActivation {
                review_id,
                presentation_id: self.last_review().presentation_id,
                verified_origin: true,
            }));
    }

    pub fn physical(&self, kind: InputKind) {
        self.event(InputSource::Physical, kind);
    }

    pub fn external(&self, kind: InputKind) {
        self.event(InputSource::ExternalInjected, kind);
    }

    fn event(&self, source: InputSource, kind: InputKind) {
        self.input.push(InputEvent {
            server_time_ms: None,
            at: Instant::now(),
            source,
            kind,
        });
    }

    pub fn log(&self, entry: &'static str) {
        self.trace.lock().unwrap().push(entry);
    }
}

pub fn envelope(status: &ControlStatus) -> Envelope {
    Envelope {
        session_id: status.session_id.clone(),
        generation_id: status.generation_id,
        scene_revision: status.scene_revision,
        observation_id: status.observation_id,
        seq: status.next_seq,
        command_id: format!("command-{}", status.next_seq),
    }
}

impl DesktopBackend for Harness {
    fn focused_input(&self) -> BoxFuture<'_, Option<FocusedInput>> {
        Box::pin(std::future::ready(self.focused))
    }

    fn element_box<'a>(
        &'a self,
        _: Rect,
        name: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<(Rect, bool)>, DesktopError>> {
        self.looked_up.lock().unwrap().push(name.map(str::to_owned));
        let item = *self.item.lock().unwrap();
        Box::pin(std::future::ready(match item {
            Some(Some(item)) => Ok(Some((item, name.is_some()))),
            Some(None) => Err(DesktopError::Unavailable("slow".into())),
            None => Ok(None),
        }))
    }

    fn document_control(&self, _: (i32, i32)) -> BoxFuture<'_, Result<Option<bool>, DesktopError>> {
        Box::pin(std::future::ready(Ok(Some(self.document_control.load(Ordering::Relaxed)))))
    }

    fn label_at(&self, point: (i32, i32)) -> BoxFuture<'_, Result<Option<String>, DesktopError>> {
        self.labelled.lock().unwrap().push(point);
        let label = self.label.lock().unwrap().clone();
        Box::pin(async move {
            match label {
                Some(label) if label.is_empty() => Err(DesktopError::Backend("label".into())),
                label => Ok(label),
            }
        })
    }

    fn dialog_at(
        &self,
        _point: (i32, i32),
    ) -> BoxFuture<'_, Result<Option<FocusedDialog>, DesktopError>> {
        if self.fail_dialog.load(Ordering::Relaxed) {
            return Box::pin(async { Err(DesktopError::Unavailable("dialog".into())) });
        }
        let hit = self.hit_dialog.lock().unwrap().clone();
        match hit {
            Some(dialog) => Box::pin(async move { Ok(Some(dialog)) }),
            None => self.focused_dialog(),
        }
    }

    fn focused_dialog(&self) -> BoxFuture<'_, Result<Option<FocusedDialog>, DesktopError>> {
        let dialog = self.dialog.lock().unwrap().clone();
        Box::pin(async move { Ok(dialog) })
    }

    fn window_stayed(&self, _: &WindowInfo) -> Option<bool> {
        Some(!self.window_moved.load(Ordering::Relaxed))
    }

    fn run_box(&self, _: Option<(i32, i32)>) -> Option<flydive::desktop::RunBox> {
        self.run_box.lock().unwrap().clone()
    }

    fn focus_kind(&self) -> BoxFuture<'_, Result<FocusKind, DesktopError>> {
        let kind = self.focus_samples.lock().unwrap().pop_front().or(*self.focus.lock().unwrap());
        Box::pin(async move { kind.ok_or_else(|| DesktopError::Backend("focus".into())) })
    }

    fn shares_mouse(&self) -> bool {
        !self.own_pointer.load(Ordering::Relaxed)
    }

    fn text_entry_evidence(&self) -> BoxFuture<'_, Result<TextEntryEvidence, DesktopError>> {
        Box::pin(async { Ok(self.entry.clone().unwrap_or(TextEntryEvidence::Clear)) })
    }

    fn open_url<'a>(
        &'a self,
        _: &'a str,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<flydive::control::DispatchDisposition, DesktopError>> {
        if let Some(window) = self.brings.lock().unwrap().take() {
            self.window.store(window.id, Ordering::Relaxed);
            let mut windows = self.windows.lock().unwrap();
            let windows = windows.get_or_insert_default();
            windows.retain(|w| w.id != window.id);
            windows.push(window);
        }
        Box::pin(async { Ok(flydive::control::DispatchDisposition::Dispatched) })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Option<Vec<FocusCandidate>>, DesktopError>> {
        let windows = self.windows.lock().unwrap().as_ref().map(|windows| {
            windows
                .iter()
                .filter(|w| w.visible)
                .map(|w| FocusCandidate {
                    id: w.id.to_string(),
                    title: w.title.into(),
                    app: w.identity().app,
                    class: None,
                })
                .collect()
        });
        Box::pin(async { Ok(windows) })
    }

    fn window_identities(
        &self,
    ) -> BoxFuture<'_, Result<Option<Vec<WindowIdentity>>, DesktopError>> {
        let windows = self.windows.lock().unwrap();
        let all = windows
            .as_ref()
            .map(|windows| windows.iter().map(FakeWindow::identity).collect());
        Box::pin(async { Ok(all) })
    }

    fn close_window<'a>(
        &'a self,
        window: &'a WindowIdentity,
    ) -> BoxFuture<'a, Result<bool, DesktopError>> {
        self.log("close");
        let mut windows = self.windows.lock().unwrap();
        let windows = windows.as_mut().unwrap();
        let found = windows.iter().any(|w| w.identity() == *window);
        if found {
            self.closes.lock().unwrap().push(window.id.clone());
            if !self.stays_open.load(Ordering::Relaxed) {
                windows.retain(|w| w.identity() != *window);
            }
        }
        Box::pin(async move { Ok(found) })
    }

    fn preflight<'a>(&'a self, pin: &'a TargetBinding) -> BoxFuture<'a, CheckResult> {
        self.probes.lock().unwrap().push(pin.anchor);
        Box::pin(std::future::ready(
            self.preflight
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(CheckResult::Matched),
        ))
    }

    fn observe(&self, request: CaptureRequest) -> BoxFuture<'_, Result<Observation, DesktopError>> {
        Box::pin(async move {
            self.log("observe");
            if let Some(mut observation) = self.observations.lock().unwrap().pop_front() {
                observation.observation_id = self.captures.fetch_add(1, Ordering::Relaxed) + 1;
                return Ok(observation);
            }
            if self.fail_capture.load(Ordering::Relaxed)
                || self.prompt.load(Ordering::Relaxed)
                || request.monitor_id.as_deref() == Some("missing")
            {
                return Err(DesktopError::Unavailable("missing monitor".into()));
            }
            if self.stall_capture.load(Ordering::Relaxed) {
                self.log("capturing");
                self.resume_capture.notified().await;
            }
            let mut frame = RgbaImage::new(64, 48);
            frame.get_pixel_mut(31, 23).0[1] = self.pixel.load(Ordering::Relaxed);
            let bounds = Rect {
                x: -20,
                y: 10,
                width: 640,
                height: 480,
            };
            let front = self.no_front.load(Ordering::Relaxed) == 0;
            if !front {
                self.no_front.fetch_sub(1, Ordering::Relaxed);
            }
            Ok(Observation {
                observation_id: self.captures.fetch_add(1, Ordering::Relaxed) + 1,
                captured_at: Instant::now(),
                bounds,
                frame: Arc::new(frame),
                monitors: vec![],
                active_window: front.then(|| WindowInfo {
                    editable: Some(true),
                    id: self.window.load(Ordering::Relaxed).to_string(),
                    title: self.title.lock().unwrap().clone().unwrap_or_else(|| "Draft".into()),
                    app: Some(
                        self.front
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or("Editor".into()),
                    ),
                    bounds: Some(bounds),
                }),
                pointer: None,
            })
        })
    }

    fn apply(
        &self,
        observation_id: u64,
        primitive: Primitive,
        token: CancellationToken,
    ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
        Box::pin(async move {
            let _held = self.actuator.lock().await;
            let started_at = Instant::now();
            if token.is_cancelled() {
                return Err(DesktopError::Cancelled);
            }
            self.tokens.lock().unwrap().push(token.clone());
            if matches!(&primitive, Primitive::Text(text) if text == "slow") {
                self.log("holding");
                token.cancelled().await;
                return Err(DesktopError::Cancelled);
            }
            if let Some(error) = self.fail_apply.lock().unwrap().take() {
                return Err(error);
            }
            self.log("apply");
            if let Some(dialog) = self.next_dialog.lock().unwrap().take() {
                *self.dialog.lock().unwrap() = Some(dialog);
            }
            if matches!(
                primitive,
                Primitive::Click { .. } | Primitive::Release { .. }
            ) && let Some(app) = self.opens.lock().unwrap().take()
            {
                *self.front.lock().unwrap() = Some(app);
            }
            self.applied
                .lock()
                .unwrap()
                .push((observation_id, primitive));
            Ok(Receipt {
                observation_id,
                started_at,
                completed_at: Instant::now(),
            })
        })
    }

    fn system_prompt(&self) -> Option<bool> {
        Some(self.prompt.load(Ordering::Relaxed))
    }

    fn refuses_input(&self, point: Option<(i32, i32)>) -> bool {
        let edge = *self.elevated_right_of.lock().unwrap();
        self.elevated.load(Ordering::Relaxed)
            || matches!((point, edge), (Some((x, _)), Some(edge)) if x > edge)
    }

    fn review_scroll_owner(&self, _: &InputEvent) -> Option<u64> {
        match self.review_scroll.load(Ordering::Relaxed) {
            0 => None,
            id => Some(id),
        }
    }

    fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        self.log("monitor");
        self.input.stream().map(Ok).boxed()
    }

    fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        Box::pin(async {
            let _held = self.actuator.lock().await;
            self.log("release");
            Ok(())
        })
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            capture: true,
            capture_exclusion: true,
            input_injection: !self.capture_only.load(Ordering::Relaxed),
            physical_input_monitoring: true,
            keyboard_confirmation: false,
            intervention: Some(flydive::desktop::InterventionCapability {
                source: flydive::desktop::InterventionSource::Fake,
                relinquishment_bound: std::time::Duration::from_millis(50),
            }),
        }
    }
}

impl Overlay for Harness {
    fn active_trusted(&self) -> Option<TrustedPresentation> {
        self.retain_card
            .load(Ordering::Relaxed)
            .then(|| TrustedPresentation::DesktopReview {
                prompt: self.last_review(),
                preview: None,
            })
    }
    fn presentation_slot(&self) -> &PresentationSlot {
        self.preview_surface.presentation_slot()
    }

    fn supports_confirmation(&self) -> bool {
        true
    }

    fn present_reserved(
        &self,
        scene: Scene,
        context: HudContext,
        ticket: PresentationTicket,
    ) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async move {
            if matches!(context.presentation, HudPresentation::DryRun(_)) {
                self.log("preview queued");
                let _permit = self.preview_gate.lock().await;
                self.preview_surface
                    .present_reserved(scene.clone(), context.clone(), ticket)
                    .await?;
                self.log("preview drawn");
                let _ack = self.preview_ack.lock().await;
            }
            self.present_hud(scene, context).await
        })
    }

    fn present(&self, scene: Scene) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.present_hud(scene, HudContext::default())
    }

    fn present_hud(
        &self,
        scene: Scene,
        context: HudContext,
    ) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async move {
            self.log("present");
            if matches!(scene.pill, PillState::Reviewing(_))
                && self.stall_prompt.load(Ordering::Relaxed)
            {
                self.log("drawing");
                futures::future::pending::<()>().await;
            }
            if self.stall_canvas.load(Ordering::Relaxed)
                && (context.pointing_cue.is_some()
                    || self.pointing_cue.lock().unwrap().is_some()
                    || context.pointer_hint.is_some()
                    || self.pointer_hint.lock().unwrap().is_some()
                    || !scene.shapes.is_empty())
            {
                self.log("canvas");
                futures::future::pending::<()>().await;
            }
            *self.pointer_hint.lock().unwrap() = context.pointer_hint;
            *self.pointing_cue.lock().unwrap() = context.pointing_cue;
            *self.notice.lock().unwrap() = context.notice;
            self.scenes.lock().unwrap().push(scene);
            Ok(())
        })
    }

    fn events(&self) -> BoxStream<'static, Result<OverlayEvent, OverlayError>> {
        self.log("hud");
        self.hud.stream().map(Ok).boxed()
    }

    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async {
            self.log("hide");
            Ok(())
        })
    }

    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async {
            self.log("restore");
            let _gate = self.restore_gate.lock().await;
            Ok(())
        })
    }
}

impl AudioBackend for Harness {
    fn capture_16k(&self) -> BoxStream<'static, Result<Pcm, AudioError>> {
        let (tx, rx) = mpsc::unbounded();
        self.microphones.lock().unwrap().push(tx);
        rx.map(Ok).boxed()
    }

    fn play_24k(&self, _: Pcm) -> BoxFuture<'_, Result<(), AudioError>> {
        Box::pin(async {
            self.log("play");
            Ok(())
        })
    }

    fn flush_playback(&self) -> BoxFuture<'_, Result<(), AudioError>> {
        Box::pin(async {
            self.log("flush");
            Ok(())
        })
    }

    fn is_playing(&self) -> bool {
        false
    }
}

impl Speech for Harness {
    fn open(&self, ctx: Ctx, input: Input<Pcm>) -> Output<SpeechEvent> {
        self.speech_tokens
            .lock()
            .unwrap()
            .push(ctx.cancellation_token);
        input
            .map(|samples| {
                Ok(match samples.as_slice() {
                    [1] => SpeechEvent::SpeechStarted,
                    [2] => SpeechEvent::Partial("dra".into()),
                    [3] => SpeechEvent::Final("draft".into()),
                    _ => SpeechEvent::Audio(samples),
                })
            })
            .boxed()
    }
}

impl Brain for Harness {
    fn supports_pointing(&self) -> bool {
        self.capabilities.brain_video
    }

    fn retire_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.retired.lock().unwrap().push(session_id.into());
        })
    }

    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        self.log("brain");
        let (tx, rx) = mpsc::unbounded();
        self.brains.lock().unwrap().push((ctx, tx));
        let history = self.brain_inputs.clone();
        let record = input.filter_map(move |item| {
            history.lock().unwrap().push(item);
            futures::future::ready(None)
        });
        stream::select(record, rx.map(Ok)).boxed()
    }
}

impl Motor for Harness {
    fn run(&self, ctx: Ctx, goal: MotorGoal, mut input: Input<Observation>) -> Output<MotorEvent> {
        self.log("motor");
        self.goals.lock().unwrap().push(goal.clone());
        self.tokens.lock().unwrap().push(ctx.cancellation_token);
        if let Some(events) = self.motor_events.lock().unwrap().take() {
            return stream::iter(events.into_iter().map(Ok)).boxed();
        }
        if matches!(goal, MotorGoal::Locate { .. })
            && let Some(target) = self.locations.lock().unwrap().pop_front()
        {
            return stream::once(async move {
                let frame = input.next().await.unwrap();
                let (x, y) = target.point;
                Ok(MotorEvent::Target {
                    observation_id: frame.observation_id,
                    point: NormPoint::from_pixel(frame.bounds, x, y).unwrap(),
                    bounds: target.bounds,
                })
            })
            .chain(stream::iter([Ok(MotorEvent::Finished {
                status: MotorStatus::Completed,
            })]))
            .boxed();
        }
        if self.capabilities.continuous_motor {
            return stream::once(async move {
                let _ = input.next().await.unwrap();
                // Finish processing after the one-frame queue fills, then demand another frame.
                tokio::time::sleep(Duration::from_millis(55)).await;
                let _ = input.next().await.unwrap();
                let frame = input.next().await.unwrap();
                Ok(MotorEvent::Samples {
                    observation_id: frame.observation_id,
                    timed_pointer_states: vec![TimedPointerState {
                        offset: Duration::ZERO,
                        state: PointerState {
                            point: NormPoint { x: 0.4, y: 0.5 },
                            left: false,
                            right: false,
                            scroll: 0,
                        },
                    }],
                })
            })
            .chain(stream::iter([Ok(MotorEvent::Finished {
                status: MotorStatus::Completed,
            })]))
            .boxed();
        }
        stream::once(async move {
            let id = input.next().await.unwrap().observation_id;
            let locate = |query| {
                Ok(MotorEvent::Target {
                    observation_id: id,
                    point: match query {
                        Target::Point(point) => point,
                        Target::Query(_) => NormPoint { x: 0.25, y: 0.75 },
                        Target::Node(_) => {
                            panic!("Owner must resolve node targets before the Motor")
                        }
                    },
                    bounds: None,
                })
            };
            let mut events = match goal {
                MotorGoal::Click { query, .. }
                | MotorGoal::Move { query }
                | MotorGoal::Locate { query }
                | MotorGoal::Scroll { target: query, .. } => vec![locate(query)],
                MotorGoal::Drag { from, to } => vec![locate(from), locate(to)],
            };
            events.push(Ok(MotorEvent::Finished {
                status: MotorStatus::Completed,
            }));
            stream::iter(events)
        })
        .flatten()
        .boxed()
    }
}

impl Verify for Harness {
    fn assess(&self, _: Ctx, check: Check) -> BoxFuture<'static, Result<Verdict, ModelError>> {
        self.log("verify");
        self.checks.lock().unwrap().push(check);
        let verdict = self.verdict.lock().unwrap().clone().unwrap_or(Verdict::Confirmed {
            reason: "matched".into(),
        });
        Box::pin(async move { Ok(verdict) })
    }
}

pub fn query_click(label: &str) -> Update {
    Update::Ready(Action::Click {
        target: Target::Query(label.into()),
        button: MouseButton::Left,
        count: 1,
    })
}

#[derive(Default)]
pub struct Recorder {
    pub io: Arc<Harness>,
    pub shown: Mutex<Vec<(Scene, HudContext)>>,
    pub cues: Mutex<Vec<HudCue>>,
    pub answers: Mutex<Vec<Option<Answer>>>,
    pub sent: Mutex<Vec<String>>,
    pub recognition: Events<Result<SpeechEvent, ModelError>>,
    pub microphone: Mutex<Option<tokio_util::sync::CancellationToken>>,
}

impl Speech for Recorder {
    fn open(&self, ctx: Ctx, _: Input<Pcm>) -> Output<SpeechEvent> {
        *self.microphone.lock().unwrap() = Some(ctx.cancellation_token);
        self.recognition.stream().boxed()
    }
}

impl Overlay for Recorder {
    fn presentation_slot(&self) -> &PresentationSlot {
        self.io.presentation_slot()
    }

    fn supports_confirmation(&self) -> bool {
        true
    }

    fn present(&self, scene: Scene) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.present(scene)
    }

    fn present_hud(
        &self,
        scene: Scene,
        context: HudContext,
    ) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async move {
            self.present(scene.clone()).await?;
            self.shown.lock().unwrap().push((scene, context));
            Ok(())
        })
    }

    fn invalidate_feedback(&self, _generation_id: u64) {
        self.io.log("invalidate");
    }

    fn set_answer(&self, answer: Option<Answer>) {
        self.answers.lock().unwrap().push(answer);
    }

    fn draft_sent(&self, command: &str) {
        self.sent.lock().unwrap().push(command.into());
    }

    fn feedback(&self, cue: HudCue) {
        self.cues.lock().unwrap().push(cue);
    }

    fn events(&self) -> BoxStream<'static, Result<OverlayEvent, OverlayError>> {
        Overlay::events(self.io.as_ref())
    }

    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.hide_for_capture()
    }

    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.restore_after_capture()
    }
}

impl Recorder {
    pub fn listening(duplex: bool) -> Arc<Self> {
        Arc::new(Self {
            io: Arc::new(Harness {
                capabilities: ModelCapabilities {
                    speech_input: true,
                    brain_audio_input: duplex,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    pub async fn start(self: &Arc<Self>) -> ControlHandle {
        self.start_with(self.io.clone(), self.io.clone()).await
    }

    pub async fn start_with(
        self: &Arc<Self>,
        desktop: Arc<dyn DesktopBackend>,
        verify: Arc<dyn Verify>,
    ) -> ControlHandle {
        start_control(
            config(),
            desktop,
            self.clone(),
            Some(self.io.clone()),
            ModelBundle {
                decider: Arc::new(NoopDecider),
                speech: self.clone(),
                brain: self.io.clone(),
                motor: self.io.clone(),
                verify,
                capabilities: self.io.capabilities,
            },
        )
        .await
        .unwrap()
    }

    pub fn last(&self) -> (Scene, HudContext) {
        self.shown.lock().unwrap().last().unwrap().clone()
    }

    pub fn partials(&self) -> Vec<String> {
        self.cues
            .lock()
            .unwrap()
            .iter()
            .filter_map(|cue| match &cue.kind {
                HudCueKind::Partial(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}
