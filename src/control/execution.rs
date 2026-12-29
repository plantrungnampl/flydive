//! One Owner-issued step survives admission, review, dispatch and verification.
use std::sync::{Mutex, OnceLock};

use super::{
    policy::{BoundDecision, PolicyAction, PolicyGate, PolicyRequest, PolicyState},
    work::Work,
    *,
};
use crate::desktop::{
    CheckResult, EntryEvidence, EntryReason, EntrySource, EntryState, InterventionSource,
    ObservationRef, SurfaceEvidence, TargetBinding, TextEntryEvidence, WindowGeometry,
    WindowIdentity,
};

pub(super) const EXTERNAL_EVIDENCE_MAX_AGE: Duration = Duration::from_millis(250);

pub(super) struct Policy {
    pub gate: PolicyGate,
    state: Mutex<PolicyState>,
    source: EntrySource,
    started: Instant,
}

impl Policy {
    pub fn new(config: &ControlConfig, desktop: &dyn DesktopBackend) -> Self {
        let source = match desktop.capabilities().intervention.map(|c| c.source) {
            Some(InterventionSource::QuartzEventTap) => EntrySource::Ax,
            Some(InterventionSource::Win32LowLevelHook) => EntrySource::Uia,
            _ if cfg!(target_os = "macos") => EntrySource::Ax,
            _ if cfg!(windows) => EntrySource::Uia,
            _ => EntrySource::AtSpi,
        };
        Self {
            gate: PolicyGate {
                settings: config.policy.clone(),
                revision: 1,
            },
            state: Mutex::new(PolicyState::for_desktop(config.unknown_text_focus, source)),
            source,
            started: Instant::now(),
        }
    }

    pub fn requires_clear(&self) -> bool {
        self.source == EntrySource::Ax || self.gate.settings.require_verified_non_protected_entry
    }

    fn entry(&self, value: &TextEntryEvidence, window: Option<WindowIdentity>) -> EntryEvidence {
        let (state, reason) = match value {
            TextEntryEvidence::Unavailable => {
                (EntryState::Unavailable, Some(EntryReason::Unsupported))
            }
            TextEntryEvidence::Protected => (EntryState::Protected, None),
            TextEntryEvidence::Clear => (EntryState::Clear, None),
            TextEntryEvidence::UnknownFocus { .. } => {
                (EntryState::UnknownFocus, Some(EntryReason::NoValue))
            }
        };
        EntryEvidence {
            window: TextEntryEvidence::sampled_window(window),
            sample: EntryEvidenceRef {
                source: self.source,
                state,
                reason,
                sampled_mono_us: self.started.elapsed().as_micros() as u64,
            },
        }
    }

    pub fn check_entry(
        &self,
        a: &Attempt,
        live: &TextEntryEvidence,
        original: &TextEntryEvidence,
    ) -> Result<(), ReviewRejection> {
        let Some(bound) = a.bound.get() else {
            return Err(ReviewRejection::EntryBlocked);
        };
        let mut request = bound.request().clone();
        request.entry = Some(self.entry(live, request.target.evidence.foreground.clone()));
        let result = self
            .gate
            .recheck(&mut self.state.lock().unwrap(), bound, &request);
        match result {
            Err(code @ (RefusalCode::ProtectedEntry | RefusalCode::EntryEvidenceRequired)) => {
                a.refuse(code);
                Err(ReviewRejection::EntryBlocked)
            }
            _ if live != original => Err(ReviewRejection::FocusChanged),
            Ok(PolicyDecision::Pass | PolicyDecision::RequireReview { .. }) => Ok(()),
            _ => Err(ReviewRejection::EntryBlocked),
        }
    }
}

pub(super) struct Progress {
    pub evidence: EvidenceRefs,
    pub dispatch: DispatchDisposition,
    pub decision: Option<PolicyDecision>,
    pub defer_proposal: bool,
    pub refusal: Option<RefusalCode>,
    /// Why the screen no longer matched the approved card.
    pub drift: Option<gate::Drift>,
    pub received: Option<bool>,
    pub application: Option<crate::surface::ApplicationDisposition>,
    pub held: Option<HeldInputs>,
}

pub(super) struct Attempt {
    pub step: StepRef,
    pub effect: Effect,
    pub deadline: Instant,
    pub progress: Mutex<Progress>,
    pub bound: OnceLock<BoundDecision>,
    pub resolved: OnceLock<ResolvedAction>,
    /// Per-step evidence. May only narrow the original admission.
    pub label: OnceLock<Option<String>>,
    pub focus: OnceLock<crate::desktop::FocusKind>,
    pub press: OnceLock<interaction::Press>,
    pub prevented: OnceLock<&'static str>,
    /// The name of the risky control at the point, for the card. Never log it.
    pub control: OnceLock<String>,
    /// The Run box that the step presses, and what it held then. Never log it.
    pub run: OnceLock<(Option<(i32, i32)>, String)>,
    /// The rule that asks for a card. A fixed name, for the log.
    pub rule: OnceLock<&'static str>,
    pub semantic: Option<Arc<work::SemanticBinding>>,
    pub hold: Option<HoldSpec>,
    /// Set once the target passed its last check and input may go out.
    pub sending: std::sync::atomic::AtomicBool,
    pub dispatch: OnceLock<crate::surface::external::Dispatch>,
    pub release: tokio_util::sync::CancellationToken,
    pub phase: Mutex<HoldState>,
    pub reconciled: tokio::sync::Notify,
}

impl Attempt {
    pub fn new(step: StepRef, effect: Effect, evidence: EvidenceRefs, deadline: Instant) -> Self {
        Self {
            step,
            effect,
            deadline,
            hold: None,
            sending: Default::default(),
            dispatch: OnceLock::new(),
            release: Default::default(),
            phase: Mutex::new(HoldState::Free),
            reconciled: Default::default(),
            bound: OnceLock::new(),
            resolved: OnceLock::new(),
            label: OnceLock::new(),
            focus: OnceLock::new(),
            press: OnceLock::new(),
            prevented: OnceLock::new(),
            control: OnceLock::new(),
            run: OnceLock::new(),
            rule: OnceLock::new(),
            semantic: None,
            progress: Mutex::new(Progress {
                evidence,
                dispatch: DispatchDisposition::NotDispatched,
                decision: None,
                defer_proposal: false,
                refusal: None,
                drift: None,
                received: None,
                application: None,
                held: None,
            }),
        }
    }

    pub fn prevent(&self, why: &'static str) -> ControlError {
        let _ = self.prevented.set(why);
        ControlError::InvalidRequest(why.into())
    }

    pub fn refuse(&self, code: RefusalCode) -> ControlError {
        let mut p = self.progress.lock().unwrap();
        let code = *p.refusal.get_or_insert(code);
        if p.dispatch == DispatchDisposition::Dispatched {
            p.dispatch = DispatchDisposition::Partial;
        }
        ControlError::InvalidRequest(code.label().into())
    }

    pub fn mark(&self, id: u64, dispatch: DispatchDisposition) {
        let mut p = self.progress.lock().unwrap();
        if !matches!(
            dispatch,
            DispatchDisposition::AlreadySatisfied | DispatchDisposition::NotDispatched
        ) {
            p.evidence.dispatched_against = self.bound.get().and_then(|b| {
                Some(ObservationRef {
                    surface_id: b.request().target.observation.surface_id,
                    observation_id: id.try_into().ok()?,
                })
            });
        }
        p.dispatch = dispatch;
    }
}

impl RefusalCode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ConfirmationUnavailable => crate::ui_copy::ERR_REVIEW_UNAVAILABLE,
            Self::ElevatedWindow => crate::ui_copy::ERR_ELEVATED_WINDOW,
            Self::PolicyDenied => "policy_denied",
            Self::PolicyUnavailable => "policy_unavailable",
            Self::StaleTarget => "stale_target",
            Self::EntryEvidenceRequired => "entry_evidence_required",
            Self::ProtectedEntry => "protected_entry",
            Self::PreflightUnavailable => "preflight_unavailable",
            Self::OutsideWindow => "outside_window",
            Self::InputUnavailable => "input_unavailable",
            Self::AdapterUnavailable => "adapter_unavailable",
            Self::ObservationExpired => "observation_expired",
            Self::StreamStalled => "stream_stalled",
            Self::SurfaceRevoked => "surface_revoked",
            _ => "stale_context",
        }
    }

    /// For the model, sent beside the code. A bare code reads as if the mouse
    /// and keyboard were broken, and the model gives up. A refusal that
    /// protects the user must never suggest another way in.
    pub(crate) fn advice(self) -> Option<&'static str> {
        Some(match self {
            Self::PreflightUnavailable => {
                "FlyDive stopped this step because it could not check where it would land. If a password, permission or administrator prompt is open, leave it alone and ask the user to answer it. Otherwise only this step was stopped. Other targets, the keyboard and the other tools may still work. Do not repeat it unchanged. Look at the latest screenshot, then choose another way to the same goal."
            }
            Self::OutsideWindow => {
                "This point is on the empty desktop, outside every window, so nothing was clicked. Do not click near it again. Look at the latest screenshot, then choose another way to the same goal."
            }
            Self::StaleTarget => {
                "FlyDive stopped this step because the screen changed. If a password, permission or administrator prompt has opened, leave it alone and ask the user to answer it. A first press may already have landed. Check the latest screenshot for a popup or a completed action, or inspect if no new image is available. Do not reuse the old coordinates. Choose the target again or reach the goal another way."
            }
            // These two do not come with a new screenshot.
            Self::StaleContext | Self::ObservationExpired => {
                "FlyDive stopped this step because the screenshot it was based on is out of date. If a password, permission or administrator prompt is open, leave it alone and ask the user to answer it. Otherwise inspect the screen, then choose the target again or reach the same goal another way."
            }
            Self::StreamStalled => {
                "FlyDive stopped this step because it has no recent picture of the screen. Wait a moment, inspect the screen, then go on."
            }
            Self::InputUnavailable => {
                "FlyDive cannot send this input now, for example because an earlier key or button is still held. Wait a moment, inspect the screen, then try once more. If it is refused again, do not repeat it. Tell the user what is left to do."
            }
            Self::EntryEvidenceRequired => {
                "FlyDive stopped this step because it could not confirm that the focused field is safe to type in. Click the field you mean, then try once more. If it is refused again, do not enter the text any other way. Ask the user to type it."
            }
            Self::ProtectedEntry => {
                "This field holds private input. Do not try to fill it in any way. Leave it open and ask the user to type in it."
            }
            Self::PolicyDenied => {
                "The user's settings do not allow this step. Do not look for a way around them. Tell the user what was blocked."
            }
            Self::PolicyUnavailable => {
                "FlyDive could not check this step against the user's settings, so it did not carry it out. Do not look for a way around the check. Tell the user what was not done."
            }
            _ => return None,
        })
    }

    /// The advice for a reason that is exactly one of these codes.
    pub(super) fn advice_for(reason: &str) -> Option<&'static str> {
        Self::from_label(reason)?.advice()
    }

    fn from_label(reason: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(reason.into())).ok()
    }
}

impl ControlError {
    /// What a failed step tells the model. A refusal keeps its plain code, so
    /// that it always comes with the same advice.
    pub(super) fn step_reason(&self) -> String {
        let code = match self {
            Self::Desktop(DesktopError::Preflight(code)) => Some(*code),
            Self::InvalidRequest(reason) | Self::Desktop(DesktopError::Unavailable(reason)) => {
                RefusalCode::from_label(reason)
            }
            _ => None,
        };
        code.map_or_else(|| self.to_string(), |code| code.label().into())
    }
}

pub(super) fn window_geometry(
    desktop: &dyn DesktopBackend,
    frame: &Observation,
) -> Option<WindowGeometry> {
    let outer_bounds = frame.active_window.as_ref()?.bounds?;
    Some(WindowGeometry {
        outer_bounds,
        visible_frame_bounds: desktop
            .window_geometry(frame.observation_id)
            .filter(|geometry| geometry.outer_bounds == outer_bounds)
            .and_then(|geometry| geometry.visible_frame_bounds),
    })
}

impl Work {
    pub(super) async fn hit_window(
        &self,
        point: (i32, i32),
        window: &WindowIdentity,
    ) -> Result<Option<WindowIdentity>, RefusalCode> {
        let desktop = self.desktop.clone();
        let window = window.clone();
        let task = tokio::task::spawn_blocking(move || desktop.hit_window(point, &window));
        tokio::select! { biased;
            _ = self.ctx.cancellation_token.cancelled() => Err(RefusalCode::StaleContext),
            result = tokio::time::timeout_at(self.ctx.deadline.min(Instant::now()+crate::subprocess::STATELESS_TIMEOUT),task)
                => result.ok().and_then(Result::ok).ok_or(RefusalCode::PreflightUnavailable),
        }
    }

    pub async fn target(
        &self,
        frame: &Observation,
        anchor: Option<(i32, i32)>,
    ) -> Result<TargetBinding, ControlError> {
        let foreground = self.desktop.window_identity(frame);
        let geometry = window_geometry(self.desktop.as_ref(), frame);
        let hit = if let (Some(point), Some(window)) = (anchor, foreground.as_ref()) {
            self.hit_window(point, window)
                .await
                .map_err(|code| self.attempt.as_ref().unwrap().refuse(code))?
        } else {
            None
        };
        let binding = self.binding.reference;
        Ok(TargetBinding {
            observation: ObservationRef {
                surface_id: binding.surface_id,
                observation_id: frame
                    .observation_id
                    .try_into()
                    .map_err(|_| DesktopError::StaleObservation(0))?,
            },
            evidence: SurfaceEvidence {
                binding,
                topology_revision: self.topology,
                layout_revision: self
                    .desktop
                    .layout_revision(frame.observation_id)
                    .unwrap_or(self.topology),
                source_revision: self.desktop.source_revision(frame.observation_id),
                foreground,
                geometry,
                hit,
            },
            anchor,
        })
    }

    /// Input the system would silently drop must not look like a step that ran.
    fn refuse_elevated(
        &self,
        a: &Attempt,
        action: &PolicyAction,
        anchor: Option<(i32, i32)>,
    ) -> Result<(), ControlError> {
        let (point, end) = match action {
            // A release that is dropped would leave the button down.
            PolicyAction::Native(ResolvedStep::Drag { to, .. }) => (anchor, Some(to.point)),
            PolicyAction::Native(ResolvedStep::Click { .. } | ResolvedStep::Scroll { .. })
            | PolicyAction::Hold(HoldSpec {
                inputs: HeldGroup::Button { .. },
                ..
            }) => (anchor, None),
            PolicyAction::Native(ResolvedStep::Key { .. } | ResolvedStep::Text(_))
            | PolicyAction::Hold(_) => (None, None),
            _ => return Ok(()),
        };
        if self.binding.kind == SurfaceKind::Native
            && (self.desktop.refuses_input(point)
                || end.is_some_and(|end| self.desktop.refuses_input(Some(end))))
        {
            return Err(a.refuse(RefusalCode::ElevatedWindow));
        }
        Ok(())
    }

    pub async fn evaluate(
        &self,
        frame: &Observation,
        pin: &ResolvedAction,
    ) -> Result<PolicyDecision, ControlError> {
        let a = self.attempt.as_ref().expect("admitted step");
        if let Some(bound) = a.bound.get() {
            return Ok(bound.decision());
        }
        let anchor = match pin.step {
            ResolvedStep::Move(t)
            | ResolvedStep::Click { target: t, .. }
            | ResolvedStep::Scroll { target: t, .. }
            | ResolvedStep::Drag { from: t, .. } => Some(t.point),
            _ => None,
        };
        let action = if a.effect == Effect::ExternalInput {
            PolicyAction::External(
                pin.gesture(a.hold.as_ref())
                    .ok_or_else(|| a.refuse(RefusalCode::InputUnavailable))?,
            )
        } else if let Some(hold) = &a.hold {
            PolicyAction::Hold(hold.clone())
        } else {
            PolicyAction::Native(pin.step.clone())
        };
        self.refuse_elevated(a, &action, anchor)?;
        let target = self.target(frame, anchor).await?;
        let entry = self
            .entry
            .as_ref()
            .map(|v| self.policy.entry(v, target.evidence.foreground.clone()));
        if let Some(TextEntryEvidence::UnknownFocus {
            application,
            window_id,
        }) = &self.entry
            && !target
                .evidence
                .foreground
                .as_ref()
                .is_some_and(|w| w.id == *window_id && w.app.as_ref() == Some(application))
        {
            return Err(ControlError::ReviewRejected(ReviewRejection::FocusChanged));
        }
        let destination = if let ResolvedStep::CloseWindow { window, .. } = &pin.step {
            Some(window.clone())
        } else if let ResolvedStep::FocusWindow(query) = &pin.step
            && (!self.policy.gate.settings.allowed_apps.is_empty()
                || self.policy.gate.settings.external.is_some())
            && let Some(windows) = self.wait(self.desktop.list_windows()).await?
            && let crate::desktop::FocusMatch::Unique(w) =
                crate::desktop::focus::pick_focus_window(&windows, query)
        {
            Some(WindowIdentity {
                id: w.id.clone(),
                app: w.app.clone(),
                process_id: None,
                lifetime: None,
            })
        } else {
            None
        };
        {
            let mut p = a.progress.lock().unwrap();
            p.evidence.entry = entry.as_ref().map(|v| v.sample);
            p.evidence.proposed_from.get_or_insert(target.observation);
        }
        let request = PolicyRequest {
            step: a.step.clone(),
            action,
            target,
            destination,
            entry,
            expires_at: a.deadline,
        };
        let decision = self.policy.gate.evaluate(
            &mut self.policy.state.lock().unwrap(),
            request,
            Some(Arc::new(crate::subprocess::OsSupervisor)),
            self.ctx.cancellation_token.clone(),
        );
        let bound = decision.await;
        let decision = bound.decision();
        let _ = a.bound.set(bound);
        a.progress.lock().unwrap().decision = Some(decision);
        if let PolicyDecision::Deny(reason) = decision {
            return Err(a.refuse(reason.refusal_code()));
        }
        Ok(decision)
    }

    pub async fn recheck_policy_target(&self, frame: &Observation) -> Result<(), ControlError> {
        let Some(a) = &self.attempt else {
            return Ok(());
        };
        let bound = a.bound.get().ok_or(ControlError::ReviewRejected(
            ReviewRejection::EvidenceUnavailable,
        ))?;
        let mut live = bound.request().clone();
        live.target.evidence = self.target(frame, live.target.anchor).await?.evidence;
        self.policy
            .gate
            .recheck(&mut self.policy.state.lock().unwrap(), bound, &live)
            .map_err(|code| {
                a.refuse(code);
                ControlError::ReviewRejected(match code {
                    RefusalCode::EntryEvidenceRequired | RefusalCode::ProtectedEntry => {
                        ReviewRejection::EntryBlocked
                    }
                    RefusalCode::StaleTarget => ReviewRejection::TargetChanged,
                    _ => ReviewRejection::AuthorityLost,
                })
            })?;
        Ok(())
    }

    pub async fn preflight(
        &self,
        frame: &Observation,
        anchor: Option<(i32, i32)>,
    ) -> Result<TargetBinding, ControlError> {
        let a = self.attempt.as_ref().expect("admitted step");
        let bound = a
            .bound
            .get()
            .ok_or_else(|| a.refuse(RefusalCode::StaleContext))?;
        let mut live = bound.request().clone();
        self.refuse_elevated(a, &live.action, anchor)?;
        let target = self.target(frame, anchor).await?;
        if self.desktop.binding() != self.binding {
            return Err(a.refuse(RefusalCode::SurfaceRevoked));
        }
        // Captures used to recheck a pin are not new proposals.
        live.target.evidence.clone_from(&target.evidence);
        if self.binding.kind != SurfaceKind::Native
            && frame.captured_at.elapsed() > EXTERNAL_EVIDENCE_MAX_AGE
        {
            return Err(a.refuse(RefusalCode::ObservationExpired));
        }
        if a.effect.requires_target_preflight() && self.binding.kind == SurfaceKind::Native {
            match self
                .wait(async { Ok::<_, DesktopError>(self.desktop.preflight(&target).await) })
                .await?
            {
                CheckResult::Changed => return Err(a.refuse(RefusalCode::StaleTarget)),
                // Opening an app or a page lands in no window. With no active
                // window it is the only way on, unless Windows itself asks.
                CheckResult::Unavailable
                    if matches!(
                        live.action,
                        PolicyAction::Native(ResolvedStep::LaunchApp(_) | ResolvedStep::OpenUrl(_))
                    ) && self.desktop.system_prompt() == Some(false) => {}
                CheckResult::Unavailable => return Err(a.refuse(RefusalCode::PreflightUnavailable)),
                CheckResult::Desktop => return Err(a.refuse(RefusalCode::OutsideWindow)),
                CheckResult::Matched => {}
            }
        }
        if live.action.requires_entry_check() {
            live.entry = Some(
                TextEntryEvidence::with_probe(async {
                    let current = self.wait(self.desktop.text_entry_evidence()).await?;
                    Ok::<_, ControlError>(
                        self.policy
                            .entry(&current, target.evidence.foreground.clone()),
                    )
                })
                .await?,
            );
        }
        if anchor != live.target.anchor && !self.continuous {
            return Err(a.refuse(RefusalCode::StaleTarget));
        }
        self.policy
            .gate
            .recheck(&mut self.policy.state.lock().unwrap(), bound, &live)
            .map_err(|code| a.refuse(code))?;
        // Windows can complete the command, and the user can change it.
        if let Some((press, command)) = a.run.get()
            && self
                .desktop
                .run_box(*press)
                .is_none_or(|open| open.command != *command)
        {
            return Err(a.refuse(RefusalCode::StaleTarget));
        }
        self.check_keyboard_pin().await?;
        a.sending.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(target)
    }
}

impl ResolvedAction {
    pub(super) fn gesture(&self, hold: Option<&HoldSpec>) -> Option<SurfaceGesture> {
        if let Some(spec) = hold {
            return Some(SurfaceGesture::Hold(spec.clone()));
        }
        let norm =
            |t: ResolvedTarget| NormPoint::from_pixel(self.bounds, t.point.0, t.point.1).ok();
        Some(match &self.step {
            ResolvedStep::Move(t) => SurfaceGesture::Move { point: norm(*t)? },
            ResolvedStep::Click {
                target,
                button,
                count,
            } => SurfaceGesture::Click {
                point: norm(*target)?,
                button: *button,
                count: *count,
            },
            ResolvedStep::Scroll { target, delta } => SurfaceGesture::Scroll {
                target: norm(*target)?,
                delta: *delta,
            },
            // The wire has no field for the way, and a straight line instead
            // would be another action.
            ResolvedStep::Drag { via, .. } if !via.is_empty() => return None,
            ResolvedStep::Drag { from, to, .. } => SurfaceGesture::Drag {
                from: norm(*from)?,
                to: norm(*to)?,
                button: MouseButton::Left,
            },
            ResolvedStep::Key { chord } => SurfaceGesture::Key {
                chord: chord.clone(),
            },
            ResolvedStep::Text(t) => SurfaceGesture::Text(t.clone()),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_reaches_the_model_as_its_plain_code_with_advice() {
        for error in [
            ControlError::InvalidRequest("preflight_unavailable".into()),
            DesktopError::Preflight(RefusalCode::PreflightUnavailable).into(),
            DesktopError::Unavailable("preflight_unavailable".into()).into(),
        ] {
            let reason = error.step_reason();
            assert_eq!(reason, "preflight_unavailable");
            let advice = ResultMsg::Failed(reason.clone()).wire_payload()["advice"].clone();
            assert!(advice.as_str().unwrap().contains("another way"));
            let block = ResultMsg::Block(BlockOutcome::Aborted {
                completed_steps: 1,
                planned_steps: 1,
                state: SessionState::Running,
                reason,
            });
            assert_eq!(block.wire_payload()["advice"], advice);
        }
    }

    #[test]
    fn an_external_surface_never_gets_a_curved_drag_as_a_straight_one() {
        let target = |point| ResolvedTarget {
            point,
            bounds: None,
        };
        let drag = |via| ResolvedAction {
            observation_id: 1,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            step: ResolvedStep::Drag {
                from: target((10, 10)),
                to: target((90, 10)),
                via,
            },
        };
        assert!(drag(vec![]).gesture(None).is_some());
        assert!(drag(vec![(50, 50)]).gesture(None).is_none());
    }

    #[test]
    fn a_point_outside_every_window_says_nothing_was_clicked() {
        let advice = RefusalCode::advice_for("outside_window").unwrap();
        assert!(advice.contains("nothing was clicked"), "{advice}");
        assert!(advice.contains("another way"), "{advice}");
    }

    #[test]
    fn other_errors_keep_their_text_and_get_no_advice() {
        let error = ControlError::from(DesktopError::Backend("launch_app failed".into()));
        let reason = error.step_reason();
        assert_eq!(reason, error.to_string());
        let payload = ResultMsg::Failed(reason).wire_payload();
        assert!(payload.get("advice").is_none());
        // Our own full sentence already says what to do.
        let review = ResultMsg::Failed(crate::ui_copy::ERR_REVIEW_UNAVAILABLE.into());
        assert!(review.wire_payload().get("advice").is_none());
    }

    #[test]
    fn a_refusal_that_protects_the_user_suggests_no_other_way() {
        for (code, rule) in [
            (
                RefusalCode::ProtectedEntry,
                "Do not try to fill it in any way",
            ),
            (
                RefusalCode::EntryEvidenceRequired,
                "do not enter the text any other way",
            ),
            (RefusalCode::PolicyDenied, "Do not look for a way around"),
            (
                RefusalCode::PolicyUnavailable,
                "Do not look for a way around",
            ),
        ] {
            let advice = RefusalCode::advice_for(code.label()).unwrap();
            assert!(advice.contains(rule), "{advice}");
            for route in [
                "another way",
                "shortcut",
                "menu",
                "launch_app",
                "focus_window",
            ] {
                assert!(!advice.contains(route), "{advice}");
            }
        }
    }

    #[test]
    fn advice_to_go_another_way_leaves_system_prompts_to_the_user() {
        // A click on a macOS permission prompt is refused with the first code.
        for code in [
            RefusalCode::PreflightUnavailable,
            RefusalCode::StaleTarget,
            RefusalCode::StaleContext,
        ] {
            let advice = code.advice().unwrap();
            let prompt = advice.find("prompt").unwrap();
            assert!(advice[prompt..].contains("leave it alone and ask the user"));
            assert!(prompt < advice.find("another way").unwrap(), "{advice}");
        }
    }
}
