//! Only the owner may turn a physical hold into a conversational cue.
use super::*;
use crate::desktop::F8Edge;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum InputUse {
    Free,
    Pointing(PointingCue),
    Actuating,
}

/// Restarts in a row that may land no action before the command waits for the user.
const MAX_AUTO_RESUMES: u8 = 10;

/// How often to look for a system prompt while a request runs.
pub(super) const PROMPT_POLL: Duration = Duration::from_millis(250);

/// The quiet time after a system prompt closes, so that its program can open.
const PROMPT_SETTLE: Duration = Duration::from_secs(2);

/// After this long the user has moved on, so only Resume continues the request.
const PROMPT_LIMIT: Duration = Duration::from_secs(5 * 60);

/// Times in a row that a request continues after a system prompt without landing an action.
const MAX_PROMPT_RESUMES: u8 = 3;

/// How long a key or button counts as held when its release never arrives.
const HELD_INPUT_LIMIT: Duration = Duration::from_secs(60);

/// A request waiting for the user to stop using the mouse and keyboard, or to
/// answer a system prompt. Escape, pause, resume or another interruption drops it.
pub(super) struct AutoResume {
    pub(super) at: Instant,
    pause: PauseId,
    after: Waiting,
    restarts: u8,
}

enum Waiting {
    Stillness {
        origin: CommandOrigin,
        text: String,
    },
    /// Continues as Resume does. The request is kept as the suspended one.
    Prompt {
        since: Instant,
    },
}

impl AutoResume {
    pub(super) fn notice(&self) -> crate::i18n::MsgKey {
        match self.after {
            Waiting::Stillness { .. } => crate::i18n::MsgKey::PauseAutoResume,
            Waiting::Prompt { .. } => crate::i18n::MsgKey::PauseSystemPrompt,
        }
    }
}

#[derive(Default)]
pub(super) struct MotionWindow {
    physical: MotionRing,
    external: MotionRing,
}

impl MotionWindow {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    fn exceeds(&mut self, event: InputEvent, deadband_px: f64) -> bool {
        let ring = match event.source {
            InputSource::Physical => &mut self.physical,
            InputSource::ExternalInjected => &mut self.external,
            InputSource::Synthetic => return false,
        };
        ring.exceeds(event, deadband_px)
    }
}

// Signed displacement in 10 ms bins. Advance only on eligible motion, so the
// window needs neither a timer nor a sample limit at high polling rates.
#[derive(Default)]
struct MotionRing {
    bins: [(f64, f64); 25],
    slot: usize,
    sum: (f64, f64),
    last: Option<InputEvent>,
    remainder: Duration,
}

impl MotionRing {
    fn exceeds(&mut self, event: InputEvent, deadband_px: f64) -> bool {
        const BIN: Duration = Duration::from_millis(10);
        let InputKind::Motion { dx, dy } = event.kind else {
            unreachable!("only motion enters the displacement window")
        };
        if let Some(last) = &self.last {
            if event.server_time_ms.is_some() == last.server_time_ms.is_some()
                && let Some(gap) = event.interval_since(last)
                && gap < BIN * self.bins.len() as u32
            {
                self.remainder += gap;
                while self.remainder >= BIN {
                    self.remainder -= BIN;
                    self.slot = (self.slot + 1) % self.bins.len();
                    let (x, y) = std::mem::take(&mut self.bins[self.slot]);
                    self.sum.0 -= x;
                    self.sum.1 -= y;
                }
            } else {
                *self = Self::default();
            }
        }
        self.last = Some(event);
        self.bins[self.slot].0 += dx;
        self.bins[self.slot].1 += dy;
        self.sum.0 += dx;
        self.sum.1 += dy;
        dx.hypot(dy) > deadband_px || self.sum.0.hypot(self.sum.1) > deadband_px
    }
}

pub(super) struct Takeover {
    started: Instant,
    epoch: ExecutionEpoch,
    source: InputSource,
    pub(super) input_class: &'static str,
    active_control: bool,
    review_state: &'static str,
    held_before: Option<usize>,
}

impl Owner {
    // Never sample a backend input mutex on the release path. A down still
    // in flight has no trustworthy count until its driver settles.
    pub(super) fn begin_takeover(
        &mut self,
        source: InputSource,
        input_class: &'static str,
        active_control: bool,
    ) {
        let held_before = if let Some(attempt) = &self.holding {
            attempt
                .phase
                .try_lock()
                .ok()
                .and_then(|phase| match *phase {
                    HoldState::Held => attempt.hold.as_ref().map(|hold| hold.inputs.edge_count()),
                    HoldState::Reserved | HoldState::Released => self.held.known_count(),
                    _ => None,
                })
        } else if self.input_use == InputUse::Actuating {
            None
        } else {
            self.held.known_count()
        };
        self.takeover = Some(Takeover {
            started: Instant::now(),
            epoch: self.authority.epoch(),
            source,
            input_class,
            active_control,
            held_before,
            review_state: match &self.pending {
                Some(p) if p.rechecking() => "rechecking",
                Some(_) => "reviewing",
                None => "none",
            },
        });
    }

    pub(super) fn takeover_settled(&mut self) {
        let Some(t) = self.takeover.take() else {
            return;
        };
        if self.protected_input {
            return;
        }
        let release_elapsed_us = t.started.elapsed().as_micros();
        use crate::desktop::InterventionSource;
        let backend = match self.desktop.capabilities().intervention.map(|i| i.source) {
            Some(InterventionSource::Evdev) => "evdev",
            Some(InterventionSource::XInput2) => "xinput2",
            Some(InterventionSource::Win32LowLevelHook) => "win32_low_level_hook",
            Some(InterventionSource::QuartzEventTap) => "quartz_event_tap",
            Some(InterventionSource::Fake) => "fake",
            None if self.desktop.external_intervention() => "external",
            None => "unknown",
        };
        let source = match t.source {
            InputSource::Physical => "physical",
            InputSource::ExternalInjected => "external_injected",
            InputSource::Synthetic => "synthetic",
        };
        fn count(value: &Option<usize>) -> &dyn tracing::Value {
            match value {
                Some(n) => n,
                None => &"unknown",
            }
        }
        let release_state = match self.held.state {
            HeldInputState::Known => "known",
            HeldInputState::ReleasePending => "release_pending",
            HeldInputState::Unknown => "unknown",
        };
        let session_tag = self.session_tag.as_str();
        let epoch = t.epoch.0;
        // The bounded visitor has twelve scalar slots. Keep the optional
        // pause bracket correlated by the same session and retired epoch.
        tracing::debug!(name: "takeover_settled", target: "flydive::control",
            session_tag, epoch, backend, source, input_class = t.input_class,
            active_control = t.active_control, review_state = t.review_state,
            threshold_exceeded = t.input_class == "motion",
            held_before = count(&t.held_before), held_after = count(&self.held.known_count()),
            release_state, release_elapsed_us);
        if let Some(pause) = self.pause {
            tracing::debug!(target: "flydive::control", session_tag, epoch, pause = pause.0, "takeover_pause");
        }
    }

    fn cue(&mut self, cue: PointingCue) {
        if let Some(brain) = &mut self.dialogue
            && let Some(epoch) = brain.epoch
            && let Some(frame) = &self.last
            && cue.observation_id == frame.observation_id
        {
            brain.enqueue(
                BrainInput::Pointing {
                    epoch,
                    observation: frame.clone(),
                    scene_revision: self.status.scene_revision,
                    cue,
                },
                None,
                self.status.scene_revision,
            );
        }
    }

    pub(super) async fn pointer_hint(
        &mut self,
        client: crate::host::ClientId,
        hint: crate::host::PointerHint,
    ) -> Result<(), ControlError> {
        let valid = self.last.as_ref().is_some_and(|f| {
            self.reference(f.observation_id) == Some(hint.source)
                && f.bounds == hint.bounds
                && f.monitors
                    .iter()
                    .any(|m| m.id == hint.display_id && m.bounds == hint.bounds)
                && self
                    .dialogue
                    .as_ref()
                    .is_some_and(|d| d.can_point(f.observation_id, self.status.scene_revision))
        });
        if !valid
            || hint.ttl_ms == 0
            || self.topology != hint.topology_revision
            || self.f8_down
            || !canvas::point(hint.point)
            || self.status.state != Running
            || self.job.is_some()
            || self.attempt.is_some()
            || self.pending.is_some()
            || self.overlay.active_trusted().is_some()
            || !self.models.brain.supports_pointing()
        {
            return Err(ControlError::InvalidRequest("stale_context".into()));
        }
        let cue = PointingCue {
            observation_id: hint.source.observation_id.get(),
            point: Some(hint.point),
        };
        self.remote.hint = Some((
            client,
            Instant::now() + Duration::from_millis(hint.ttl_ms.into()),
            hint,
        ));
        self.input_use = InputUse::Pointing(cue);
        if let Err(error) = self.paint_pointing().await {
            self.retire_pointing();
            return Err(error.into());
        }
        self.cue(cue);
        Ok(())
    }

    pub(super) fn retire_pointing(&mut self) {
        self.hint_repaint = None;
        self.remote.hint = None;
        if let InputUse::Pointing(cue) = self.input_use {
            self.input_use = InputUse::Free;
            self.cue(PointingCue { point: None, ..cue });
        }
    }

    // This runs on the input loop. Bound both drawing and clearing the ring.
    pub(super) fn paint_pointing(&mut self) -> BoxFuture<'static, Result<(), OverlayError>> {
        self.hint_repaint = None;
        let overlay = self.overlay.clone();
        let (scene, context) = (self.scene(), self.hud_context());
        Box::pin(async move {
            tokio::time::timeout(
                Duration::from_millis(80),
                overlay.present_hud(scene, context),
            )
            .await
            .map_err(|_| OverlayError::Unavailable("Pointing display timed out".into()))?
        })
    }

    async fn pointing_input(&mut self, event: &InputEvent) -> bool {
        let edge = event.f8_edge(self.config.conversational_pointing);
        match edge {
            Some(F8Edge::Down) => {
                if self.f8_down {
                    return true;
                }
                self.f8_down = true;
                if self.remote.hint.is_some() {
                    if self.last.as_ref().and_then(|f| f.pointer).is_none() {
                        self.retire_pointing();
                        self.hint_repaint = Some(self.paint_pointing());
                        return true;
                    }
                    self.remote.hint = None;
                    self.input_use = InputUse::Free;
                }
            }
            Some(F8Edge::Up) => self.f8_down = false,
            None if self.remote.hint.is_some() => return false,
            None => {}
        }
        // A configured pointing key has no function on a trusted review card.
        if self.status.state == Reviewing {
            return edge.is_some();
        }
        if edge == Some(F8Edge::Up)
            && self.remote.hint.is_none()
            && matches!(self.input_use, InputUse::Pointing(_))
        {
            self.retire_pointing();
            if let Err(error) = self.paint_pointing().await {
                self.report_error(error);
            }
            return true;
        }
        let Some(frame) = &self.last else {
            return false;
        };
        let point = match (self.input_use, edge, &event.kind) {
            (InputUse::Free, Some(F8Edge::Down), _) => {
                let Some(pointer) = frame.pointer else {
                    return false;
                };
                self.desktop
                    .user_pointer()
                    .and_then(|(x, y)| NormPoint::from_pixel(frame.bounds, x, y).ok())
                    .unwrap_or(pointer.point)
            }
            (InputUse::Pointing(_), Some(F8Edge::Down), _) => return true,
            (InputUse::Pointing(cue), _, InputKind::Motion { dx, dy })
                if frame.observation_id == cue.observation_id =>
            {
                let Some(mut point) = cue.point else {
                    return false;
                };
                let shift = |p: f64, delta: f64, extent: u32| {
                    if extent <= 1 {
                        0.
                    } else {
                        (p + delta / f64::from(extent - 1)).clamp(0., 1.)
                    }
                };
                point.x = shift(point.x, *dx, frame.bounds.width);
                point.y = shift(point.y, *dy, frame.bounds.height);
                if Some(point) == cue.point {
                    return true;
                }
                point
            }
            _ => return false,
        };
        if self.status.state != Running
            || self.job.is_some()
            || self.pending.is_some()
            || self.overlay.active_trusted().is_some()
            || self.monitor != MonitorState::Healthy
            || !self.intervention_available()
            || !self.models.brain.supports_pointing()
            || !self
                .dialogue
                .as_ref()
                .is_some_and(|d| d.can_point(frame.observation_id, self.status.scene_revision))
        {
            self.retire_pointing();
            return false;
        }
        let cue = PointingCue {
            observation_id: frame.observation_id,
            point: Some(point),
        };
        self.input_use = InputUse::Pointing(cue);
        if let Err(error) = self.paint_pointing().await {
            self.retire_pointing();
            self.report_error(error);
            // The original request may already be queued on the native thread.
            let _ = self.paint_pointing().await;
        } else {
            self.cue(cue);
        }
        true
    }

    fn active_automated_control(&self, at: Instant) -> bool {
        if let Some(p) = &self.pending {
            return p.rechecking();
        }
        if self.input_use == InputUse::Actuating || !self.held.clear() {
            return true;
        }
        if self.config.execution_mode == ExecutionMode::Guide {
            return false;
        }
        self.attempt.is_some()
            || (self.status.state == Running
                && (self.dialogue.as_ref().is_some_and(|d| !d.dormant)
                    || self.command_origin.is_some()))
            || (matches!(self.status.state, Ready | Listening)
                && (self.authority.current_owner().is_some() || self.browser_check.is_some()))
            || (self.status.state == Listening
                && self.takeover_until.is_some_and(|until| at <= until))
    }

    /// A click, scroll or key press of the user that can have reached an app.
    fn reaches_an_app(&self, event: &InputEvent) -> bool {
        match event.kind {
            _ if event.source == InputSource::Synthetic => false,
            // Typing in the command box stays in FlyDive.
            InputKind::Key { pressed, .. } => pressed && self.status.state != Editing,
            InputKind::Button {
                pressed,
                on_overlay,
                ..
            } => pressed && !(on_overlay && event.source == InputSource::Physical),
            InputKind::Scroll { delta } => delta != 0,
            InputKind::Motion { .. } | InputKind::Confirm { .. } => false,
        }
    }

    pub(super) async fn input(&mut self, event: InputEvent) {
        if self.reaches_an_app(&event) {
            self.opened.lock().unwrap().user_input();
            // The content under a drawing changes with a click or the wheel.
            // A key can be the shortcut for a screenshot of it.
            if !matches!(event.kind, InputKind::Key { .. }) && self.idle_mark() {
                self.remove_mark().await;
            }
        }
        if let InputKind::Confirm { presentation_id } = event.kind {
            // The hook saw one exact card. It may have closed or changed since.
            if event.source == InputSource::Physical
                && let Some(pending) = &self.pending
                && pending.prompt.presentation_id == presentation_id
            {
                let id = pending.prompt.review_id;
                self.activate_review(id, ReviewOrigin::PhysicalShortcut)
                    .await;
            }
            return;
        }
        if event.is_interrupting_escape(self.config.interrupt_on_external_input) {
            self.cancel_auto_resume().await;
        } else {
            self.extend_auto_resume(&event);
        }
        if !event
            .source
            .may_interrupt(self.config.interrupt_on_external_input)
        {
            return;
        }
        let physical = event.source == InputSource::Physical;
        if physical && self.input_use != InputUse::Actuating && self.pointing_input(&event).await {
            self.motion.clear();
            return;
        }
        let cause = if physical {
            PauseCause::PhysicalTakeover
        } else {
            PauseCause::ExternalInput
        };
        // Physical events can queue while a local speech interruption drains.
        let running = self.active_automated_control(event.at);
        let key_down = matches!(event.kind, InputKind::Key { pressed: true, .. });
        let source = event.source;
        let quiet = self.quiet_after(&event.kind);
        let input_class = match event.kind {
            InputKind::Motion { .. } => "motion",
            InputKind::Button { .. } => "button",
            InputKind::Scroll { .. } => "scroll",
            InputKind::Key { .. } | InputKind::Confirm { .. } => "keyboard",
        };
        let takeover = match event.kind {
            _ if event.is_interrupting_escape(self.config.interrupt_on_external_input) => {
                if self
                    .last_escape
                    .as_ref()
                    .and_then(|last| event.interval_since(last))
                    .is_some_and(|gap| gap <= DOUBLE_ESCAPE_WINDOW)
                {
                    self.last_escape = None;
                    self.begin_takeover(source, input_class, running);
                    let _ = self.interrupt(Terminated).await;
                    return;
                }
                self.last_escape = Some(event);
                if !matches!(self.status.state, Paused | Terminated) {
                    self.begin_takeover(source, input_class, running);
                    let _ = self.pause_for(cause).await;
                }
                // Escape abandons the request. Other takeovers only suspend it.
                self.context.clear_unfinished();
                self.forget_suspended().await;
                return;
            }
            InputKind::Key { key, pressed } if physical && self.status.state == Reviewing => {
                match key.to_ascii_lowercase().as_str() {
                    "ctrl" | "control" | "control_l" | "control_r" => {
                        if let Some(pending) = &self.pending {
                            pending.hold_ctrl(pressed);
                        }
                        self.review_ctrl = pressed && self.job.is_none();
                        return;
                    }
                    "enter" | "return" | "ctrl+enter"
                        if pressed
                            && (self.review_ctrl || key.eq_ignore_ascii_case("ctrl+enter")) =>
                    {
                        self.review_ctrl = false;
                        self.activate_review(
                            self.status.review_id.unwrap(),
                            ReviewOrigin::PhysicalShortcut,
                        )
                        .await;
                        return;
                    }
                    _ => pressed,
                }
            }
            InputKind::Key { pressed, .. } => pressed,
            InputKind::Confirm { .. } => false,
            // The user must be able to move the pointer to a trusted decision.
            InputKind::Motion { .. } => {
                if running
                    && (self.pending.as_ref().is_some_and(Pending::rechecking)
                        || self.overlay.active_trusted().is_none())
                {
                    let moved = self.motion.exceeds(event, self.config.deadband_px);
                    if moved && let Some(pending) = &self.pending {
                        pending.pointer_moved();
                    }
                    // With our own pointer, the user can keep using the mouse.
                    moved && !self.approved_and_unsent() && self.desktop.shares_mouse()
                } else {
                    if let Some(pending) = &self.pending {
                        pending.pointer_moved();
                    }
                    self.motion.clear();
                    false
                }
            }
            InputKind::Button {
                pressed,
                on_overlay,
                ..
            } => pressed && !(physical && on_overlay),
            InputKind::Scroll { delta } => {
                let owned = physical
                    && self.status.state == Reviewing
                    && self.pending.as_ref().is_some_and(|pending| {
                        !pending.withdrawn
                            && pending.pin.is_some()
                            && self.desktop.review_scroll_owner(&event)
                                == Some(pending.prompt.presentation_id)
                    });
                delta != 0 && !owned
            }
        };
        let key_takeover = key_down
            && self.status.state == Running
            && !self.remote.active()
            && self.config.execution_mode != ExecutionMode::Guide;
        if takeover && (running || key_takeover || self.status.state == Reviewing) {
            let resume = physical.then(|| self.resumable_request()).flatten();
            self.begin_takeover(source, input_class, running);
            if self.pause_for(cause).await.is_ok()
                && let (Some((origin, text, restarts)), Some(pause)) = (resume, self.pause)
            {
                self.auto_resume = Some(AutoResume {
                    at: Instant::now() + quiet,
                    pause,
                    after: Waiting::Stillness { origin, text },
                    restarts,
                });
                self.present_or_report().await;
            }
        }
    }

    /// The user has approved this step and no input has gone out yet.
    fn approved_and_unsent(&self) -> bool {
        self.pending.as_ref().map_or_else(
            || {
                // A spent approval counts until its new card is up.
                (self.reconfirmed > 0 || self.active_step.as_ref().is_some_and(|s| s.confirmed))
                    && self
                        .attempt
                        .as_ref()
                        .is_some_and(|a| !a.sending.load(std::sync::atomic::Ordering::Relaxed))
            },
            Pending::rechecking,
        )
    }

    /// The quiet time to wait after this event.
    fn quiet_after(&self, kind: &InputKind) -> Duration {
        match kind {
            // A held key or button may send nothing more until its release.
            InputKind::Key { pressed: true, .. } | InputKind::Button { pressed: true, .. } => {
                HELD_INPUT_LIMIT
            }
            _ => {
                let quiet = Duration::from_secs(self.config.auto_resume_secs.into());
                match &self.auto_resume {
                    Some(wait) if matches!(wait.after, Waiting::Prompt { .. }) => {
                        quiet.max(PROMPT_SETTLE)
                    }
                    _ => quiet,
                }
            }
        }
    }

    /// Whether a system prompt could interrupt a local request now, or already has.
    /// Clients learn of it from the action that fails.
    pub(super) fn watches_prompt(&self) -> bool {
        match &self.auto_resume {
            Some(wait) => matches!(wait.after, Waiting::Prompt { .. }),
            None => {
                self.status.state == Running
                    && !self.remote.active()
                    && self
                        .command_origin
                        .is_some_and(|o| o.can_remember() && o != CommandOrigin::Cli)
            }
        }
    }

    pub(super) async fn check_prompt(&mut self) {
        let quiet = self.quiet_after(&InputKind::Scroll { delta: 0 });
        let Some(wait) = &mut self.auto_resume else {
            self.pause_for_open_prompt().await;
            return;
        };
        if let Waiting::Prompt { since } = wait.after
            && self.desktop.system_prompt() == Some(true)
        {
            wait.at = Instant::now() + quiet;
            if since.elapsed() > PROMPT_LIMIT {
                self.cancel_auto_resume().await;
            }
        }
    }

    /// Wait while the user answers a system prompt, then carry on. False when
    /// no prompt is open or a client is in control, and nothing changed.
    pub(super) async fn pause_for_open_prompt(&mut self) -> bool {
        if self.remote.active()
            || matches!(self.status.state, Paused | Editing | Terminated)
            || self.desktop.system_prompt() != Some(true)
        {
            return false;
        }
        let restarts = if self.landed_action() {
            1
        } else {
            self.auto_resumes + 1
        };
        let paused = self.pause_for(PauseCause::SystemPrompt).await;
        // Drawing can fail behind the prompt. The request is still kept then.
        if (paused.is_ok() || self.suspended.is_some())
            && restarts <= MAX_PROMPT_RESUMES
            && let Some(pause) = self.pause
        {
            let since = Instant::now();
            self.auto_resume = Some(AutoResume {
                at: since + PROMPT_SETTLE,
                pause,
                after: Waiting::Prompt { since },
                restarts,
            });
            self.present_or_report().await;
        }
        true
    }

    fn extend_auto_resume(&mut self, event: &InputEvent) {
        // Input methods inject the characters they compose, so injected keys
        // are the user typing. Injected motion alone can be a pointer jiggler.
        let user = match event.source {
            InputSource::Physical => true,
            InputSource::ExternalInjected => !matches!(event.kind, InputKind::Motion { .. }),
            InputSource::Synthetic => false,
        };
        let at = Instant::now() + self.quiet_after(&event.kind);
        if user && let Some(wait) = &mut self.auto_resume {
            wait.at = match event.kind {
                InputKind::Key { .. } | InputKind::Button { .. } | InputKind::Confirm { .. } => at,
                // Dragging or scrolling does not end a hold.
                InputKind::Motion { .. } | InputKind::Scroll { .. } => wait.at.max(at),
            };
        }
    }

    /// The local Brain request that a physical takeover may restart, with the
    /// restarts in a row it will then have used without landing an action.
    fn resumable_request(&self) -> Option<(CommandOrigin, String, u8)> {
        // A CLI caller has already been told that its command was cancelled.
        let origin = self
            .command_origin
            .filter(|origin| *origin != CommandOrigin::Cli)?;
        let used = if self.landed_action() {
            0
        } else {
            self.auto_resumes
        };
        (self.config.auto_resume_secs != 0
            && used < MAX_AUTO_RESUMES
            && self.status.state == Running
            && self.pending.is_none()
            && self.config.execution_mode != ExecutionMode::Guide
            && !self.used_approval()
            && !self.answered())
        .then(|| self.unfinished_request())
        .flatten()
        .map(|text| (origin, text, used + 1))
    }

    pub(super) async fn cancel_auto_resume(&mut self) {
        if self.auto_resume.take().is_some() {
            self.present_or_report().await;
        }
    }

    /// The user dropped the request, so Resume has nothing to continue.
    pub(super) async fn forget_suspended(&mut self) {
        if self.suspended.take().is_some() {
            self.present_or_report().await;
        }
    }

    /// The user pressed Resume. A request that was cut short starts a new turn
    /// from a fresh capture. No coordinate, approval or authority is reused.
    pub(super) async fn resume_request(&mut self) -> Result<(), ControlError> {
        let request = self.suspended.take();
        if let Err(error) = self.resume().await {
            self.suspended = request;
            return Err(error);
        }
        let Some(request) = request else {
            return Ok(());
        };
        let interaction = self.interaction.clone();
        let approved = std::mem::take(&mut self.approved);
        self.auto_resumes = 0;
        self.context.restore_unfinished(request.unfinished);
        self.context.set_task_list(request.task_list);
        let (reply, mut refused) = tokio::sync::oneshot::channel();
        let reply = Some(CommandReply::Accepted(reply));
        self.admit_command(request.origin, request.text, reply, None)
            .await;
        self.approved = approved;
        self.interaction = interaction;
        self.resumed = true;
        if let Ok(Err(error)) = refused.try_recv() {
            self.report_error(error);
        }
        Ok(())
    }

    pub(super) async fn present_or_report(&mut self) {
        if let Err(error) = self.present().await {
            self.report_error(error);
        }
    }

    /// Start a new turn from a fresh capture. No coordinate, approval or
    /// authority from the interrupted turn is reused.
    pub(super) async fn resume_after_stillness(&mut self) {
        let Some(wait) = self.auto_resume.take() else {
            return;
        };
        if self.status.state != Paused
            || self.pause != Some(wait.pause)
            || self.holding.is_some()
            || self.overlay.active_trusted().is_some()
        {
            self.present_or_report().await;
            return;
        }
        let resumed = match wait.after {
            Waiting::Stillness { origin, text } => {
                let resumed = self.resume().await;
                if resumed.is_ok() {
                    self.auto_resumes = wait.restarts;
                    let interaction = self.interaction.clone();
                    self.admit_command(origin, text, None, None).await;
                    self.interaction = interaction;
                }
                resumed
            }
            Waiting::Prompt { .. } => {
                let resumed = self.resume_request().await;
                self.auto_resumes = wait.restarts;
                resumed
            }
        };
        if resumed.is_err() {
            self.present_or_report().await;
        }
    }
}
