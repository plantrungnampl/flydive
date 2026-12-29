use super::{Action, ControlError, Duration, Reason, Target, Update, Work, gate};
use crate::control::ExecutionMode;
use crate::desktop::{DesktopError, FocusKind, MouseButton, TextEntryEvidence};
use crate::models::{
    ModelError, RiskEscalation, RiskInput,
    motor::{is_explicit, is_explicit_query, resolve_explicit},
};

/// Points and pixel bounds refer to the frame the model saw. Descriptive
/// queries can be resolved against a fresh capture on the first turn.
pub(super) fn uses_frame_coordinates(update: &Update) -> bool {
    match update {
        Update::SceneDelta { changes, .. } => !changes.is_empty(),
        Update::SemanticAction { intent, target, .. }
            if intent.eq_ignore_ascii_case("click") || gate::destructive(intent) =>
        {
            let query = if target.trim().is_empty() {
                intent
            } else {
                target
            };
            is_explicit_query(query)
        }
        Update::Ready(action) => match action {
            Action::Click { target, .. }
            | Action::Move { target }
            | Action::Scroll { target, .. }
            | Action::Inspect {
                target: Some(target),
            } => is_explicit(target),
            Action::Drag { from, to, via } => {
                is_explicit(from) || is_explicit(to) || !via.is_empty()
            }
            Action::Circle { .. }
            | Action::Box { .. }
            | Action::Arrow { .. }
            | Action::Label { .. } => true,
            Action::Inspect { target: None }
            | Action::Clear
            | Action::Stop
            | Action::Wait(_)
            | Action::Key { .. }
            | Action::Text(_) => false,
        },
        Update::Block(block) => block
            .steps()
            .iter()
            .any(|step| uses_frame_coordinates(&Update::Ready(step.clone().into()))),
        _ => false,
    }
}

/// Final disposition of one step, including the repeat guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionDecision {
    Allow,
    Plan(crate::control::ResolvedAction),
    Review { review_id: u64 },
    Block(Reason),
    RepeatBlocked,
}

pub(super) struct SafetyAdmission {
    pub review_id: u64,
    pub repeated: bool,
    pub visual_context: bool,
    pub block_source: Option<super::Observation>,
}

/// Where a click or a drag given by coordinates ends.
fn end_point(update: &Update) -> Option<Target> {
    let target = match update {
        Update::Ready(Action::Click { target, .. } | Action::Drag { to: target, .. }) => {
            target.clone()
        }
        Update::SemanticAction { intent, target, .. } if intent.eq_ignore_ascii_case("click") => {
            Target::Query(target.clone())
        }
        _ => return None,
    };
    (!matches!(target, Target::Node(_)) && is_explicit(&target)).then_some(target)
}

// A risk check needs fresh evidence without replacing a caller's observation.
async fn risk_capture(work: &mut Work) -> Result<super::Observation, ControlError> {
    let request = work.capture_request.clone();
    if work.last.is_some() {
        work.capture_raw(request, None).await
    } else {
        work.capture(request).await
    }
}

impl SafetyAdmission {
    pub async fn decide(
        &self,
        update: &Update,
        work: &mut Work,
    ) -> Result<AdmissionDecision, ControlError> {
        let nodes = update.node_ids().next().is_some();
        let mut base = self.safety(update, work, nodes).await?;
        let review = matches!(base, AdmissionDecision::Review { .. });
        if !matches!(
            base,
            AdmissionDecision::Allow | AdmissionDecision::Review { .. }
        ) || (review && !work.overlay.supports_confirmation() && work.entry.is_none())
        {
            return Ok(base);
        }
        let Some(attempt) = work.attempt.clone() else {
            return Ok(base);
        };
        // The card has to name the window that will close.
        let closes = matches!(update, Update::SemanticAction { intent, .. }
            if intent.eq_ignore_ascii_case("close_window"));
        // Unrestricted native trajectories resolve at their actual motor edge.
        // A configured policy must see the resolved proposal before review.
        if !nodes
            && !closes
            && work.policy.gate.settings == Default::default()
            && work.entry.is_none()
            && attempt.hold.is_none()
            && attempt.effect == super::Effect::DesktopInput
            && (review
                || matches!(update, Update::Ready(_))
                || matches!(update,Update::SemanticAction{intent,..} if intent.eq_ignore_ascii_case("focus_window")))
        {
            return Ok(base);
        }
        let frame = work.before().await?;
        let pin = work.resolve(update, &frame, frame.bounds).await?;
        if matches!(base, AdmissionDecision::Allow)
            && match &pin.step {
                super::ResolvedStep::LaunchApp(id) => gate::shell(id) || gate::installs(id),
                super::ResolvedStep::CloseWindow { window, .. } => {
                    !work.opened.lock().unwrap().owns(window)
                }
                _ => false,
            }
        {
            let _ = attempt.rule.set(match &pin.step {
                super::ResolvedStep::CloseWindow { .. } => "close_window",
                _ => "launch",
            });
            base = AdmissionDecision::Review {
                review_id: self.review_id,
            };
        }
        if let super::ResolvedStep::CloseWindow { title, .. } = &pin.step {
            let _ = attempt.control.set(title.clone());
        }
        let decision = match work.evaluate(&frame, &pin).await {
            Ok(decision) => decision,
            Err(err) => {
                if let Some(code) = attempt.progress.lock().unwrap().refusal {
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
                return Err(err);
            }
        };
        let _ = attempt.resolved.set(pin);
        match decision.restrict(
            base,
            work.overlay
                .supports_confirmation()
                .then_some(self.review_id),
        ) {
            Ok(admission) => {
                // Keeps the first rule, so this names only a card of the policy's own.
                let _ = attempt.rule.set("policy");
                Ok(admission)
            }
            Err(code) => {
                attempt.refuse(code);
                Ok(AdmissionDecision::Block(code.label().into()))
            }
        }
    }

    /// Check the dialog at the actual hit point, even for unnamed icons.
    /// The focused window may be unrelated. Never log the label.
    async fn risky_label(&self, update: &Update, work: &mut Work) -> Result<bool, ControlError> {
        let Some(target) = end_point(update) else {
            return Ok(false);
        };
        if work.binding.kind != crate::surface::SurfaceKind::Native {
            return Ok(false);
        }
        // This closes a tab in a browser and in most editors.
        let middle = matches!(
            update,
            Update::Ready(Action::Click {
                button: MouseButton::Middle,
                ..
            })
        );
        let screen = match &work.last {
            Some(frame) => frame.bounds,
            None => work.capture(work.capture_request.clone()).await?.bounds,
        };
        let Ok(Some((point, _))) = resolve_explicit(&target, screen) else {
            return Ok(false);
        };
        let Ok(pixel) = point.to_pixel(screen) else {
            return Ok(false);
        };
        let label = match work.wait(work.desktop.label_at(pixel)).await {
            Ok(Some(label)) => Some(label),
            Ok(None) => {
                tracing::info!(target: "flydive::control", code="no_name", "click_label_unknown");
                None
            }
            Err(ControlError::Desktop(DesktopError::Cancelled)) => {
                return Err(DesktopError::Cancelled.into());
            }
            Err(ControlError::Desktop(_)) => {
                tracing::info!(target: "flydive::control", code="lookup_failed", "click_label_unknown");
                None
            }
            Err(error) => return Err(error),
        };
        if let Some(a) = &work.attempt {
            let _ = a.label.set(label.clone());
        }
        let review = (middle && label.as_deref().is_some_and(gate::on_tab))
            || work.review_button(label.as_deref(), Some(pixel)).await?;
        if review
            && let (Some(attempt), Some(name)) = (
                &work.attempt,
                label.as_deref().and_then(|s| s.lines().next()),
            )
        {
            let _ = attempt.control.set(name.to_owned());
        }
        Ok(review)
    }

    /// Whether this step runs what the Run box holds, and has to ask first.
    async fn runs(&self, update: &Update, work: &mut Work) -> Result<Option<bool>, ControlError> {
        if gate::any_enter(update) || gate::typed(update).is_some() {
            return Ok(work.runs(update, None));
        }
        let Some(target) = end_point(update) else {
            // Where a described control is comes later, so its name decides.
            return Ok(gate::clicked_name(update)
                .filter(|name| gate::accepts(name))
                .and_then(|_| work.runs(update, None)));
        };
        let screen = match &work.last {
            Some(frame) => frame.bounds,
            None => work.capture(work.capture_request.clone()).await?.bounds,
        };
        Ok(match resolve_explicit(&target, screen) {
            Ok(Some((point, _))) => point
                .to_pixel(screen)
                .ok()
                .and_then(|pixel| work.runs(update, Some(pixel))),
            _ => None,
        })
    }

    /// Enter sends, submits or runs something from most text fields and dialogs.
    /// In a search box, a document, a harmless control or on a web page itself it
    /// does not. Anything unknown still asks.
    async fn enter_is_routine(
        &self,
        work: &mut Work,
        lines: Option<&Update>,
    ) -> Result<bool, ControlError> {
        if work.binding.kind != crate::surface::SurfaceKind::Native {
            return Ok(false);
        }
        if let Some(&kind) = work.attempt.as_ref().and_then(|a| a.focus.get()) {
            return Ok(lines.is_none() && matches!(kind,
                FocusKind::ExplorerFolder | FocusKind::ExplorerRename |
                FocusKind::ExplorerSearch | FocusKind::Search));
        }
        let code = match work.wait(work.desktop.focus_kind()).await {
            // The menu of a browser takes the key before the page does.
            Ok(FocusKind::Page) => {
                return Ok(
                    lines.is_none() && work.dialog().await?.is_none_or(|open| open.menu.is_empty())
                );
            }
            Ok(
                kind @ (FocusKind::Search | FocusKind::Text | FocusKind::Cell | FocusKind::Item),
            ) => {
                // Letters of the text would choose other items first. In a
                // dialog, Enter on an item can press the default button.
                return Ok(lines.is_none_or(|text| match kind {
                    FocusKind::Item => false,
                    FocusKind::Search => gate::searches_once(text),
                    _ => true,
                }) && work.dialog().await?.is_none_or(|open| {
                    !gate::at_risk(&open) && (kind != FocusKind::Item || open.text.is_empty())
                }));
            }
            Ok(kind) => kind.code(),
            Err(ControlError::Desktop(DesktopError::Cancelled)) => {
                return Err(DesktopError::Cancelled.into());
            }
            Err(ControlError::Desktop(_)) => "lookup_failed",
            Err(error) => return Err(error),
        };
        tracing::info!(target: "flydive::control", code, "enter_asks");
        Ok(false)
    }

    /// What has the keyboard focus. A failed lookup is None.
    async fn focus(&self, work: &mut Work) -> Result<Option<FocusKind>, ControlError> {
        if work.binding.kind != crate::surface::SurfaceKind::Native {
            return Ok(None);
        }
        match work.wait(work.desktop.focus_kind()).await {
            Ok(kind) => Ok(Some(kind)),
            Err(ControlError::Desktop(DesktopError::Cancelled)) => {
                Err(DesktopError::Cancelled.into())
            }
            Err(ControlError::Desktop(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn safety(
        &self,
        update: &Update,
        work: &mut Work,
        nodes: bool,
    ) -> Result<AdmissionDecision, ControlError> {
        if matches!(update, Update::StillExport) {
            return Ok(if work.ctx.execution_mode == ExecutionMode::StepConfirm {
                AdmissionDecision::Review {
                    review_id: self.review_id,
                }
            } else {
                AdmissionDecision::Allow
            });
        }
        super::ControlValidation::update(update)?;
        let mode = work.ctx.execution_mode;
        if mode == ExecutionMode::Guide {
            return Ok(AdmissionDecision::Block(
                "Desktop input is disabled in Guide mode".into(),
            ));
        }
        let mut node_review = false;
        if nodes {
            let checked = if work.semantic.is_some() {
                let source = self.block_source.as_ref().or(work.last.as_ref()).cloned();
                let frame = work.capture(work.capture_request.clone()).await?;
                work.check_nodes(update, &frame, source.as_ref()).await
            } else {
                Err(super::RefusalCode::StaleContext)
            };
            match checked {
                Ok(review) => node_review = review,
                Err(code) => {
                    if let Some(attempt) = &work.attempt {
                        attempt.refuse(code);
                    }
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
            }
        }
        if mode == ExecutionMode::DryRun {
            let frame = work.before().await?;
            let action = match update {
                Update::Ready(Action::Wait(delay)) => super::ResolvedAction::wait(&frame, *delay),
                _ => work.resolve(update, &frame, frame.bounds).await?,
            };
            return Ok(AdmissionDecision::Plan(action));
        }
        if self.repeated {
            return Ok(AdmissionDecision::RepeatBlocked);
        }
        // A proposal without a source gets its normal capture during review
        // or execution. Never take a second snapshot just to identify the app.
        if let Some(frame) = &work.last
            && let Some(reason) = work.guard_keyboard(frame, update).await?
        {
            if let Some(attempt) = &work.attempt {
                attempt.prevent(reason);
            }
            return Ok(AdmissionDecision::Block(reason.into()));
        }
        if work.binding.kind == crate::surface::SurfaceKind::Native
            && !matches!(update, Update::Ready(Action::Drag { .. }))
            && let Some(target) = end_point(update)
            && let Some(frame) = work.last.as_ref()
            && let Some((point, _)) = resolve_explicit(&target, frame.bounds)?
            && let Some(reason) = work.guard_click(frame, point.to_pixel(frame.bounds)?).await?
        {
            if let Some(attempt) = &work.attempt {
                attempt.prevent(reason);
            }
            return Ok(AdmissionDecision::Block(reason.into()));
        }
        // A menu may have appeared after the model chose these coordinates.
        // Keep the source for dispatch, and reuse the risk capture for comparison.
        let pointer_frame = if (self.visual_context || self.block_source.is_some())
            && work.binding.kind == crate::surface::SurfaceKind::Native
            && mode == ExecutionMode::Standard
            && !matches!(update, Update::Ready(Action::Drag { .. }))
            && let Some(target) = end_point(update)
        {
            let current = match risk_capture(work).await {
                Ok(frame) => frame,
                Err(error) => {
                    work.last = None;
                    return Err(error);
                }
            };
            if let Some(source) = self.block_source.as_ref().or(work.last.as_ref())
                && let Some((point, _)) = resolve_explicit(&target, source.bounds)?
            {
                let at = point.to_pixel(source.bounds)?;
                if let Err(code) = Work::check_press_source(source, &current, at) {
                    if let Some(attempt) = &work.attempt {
                        attempt.refuse(code);
                    }
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
            }
            Some(current.frame)
        } else {
            None
        };
        let mut accepts_loss = false;
        if gate::protected_entry(update) {
            // One after the other: the program must answer the password check
            // within its short limit, and a second lookup would slow it down.
            work.entry = Some(work.wait(work.desktop.text_entry_evidence()).await?);
            if gate::typed(update).is_some()
                && let Some(dialog) = work.dialog().await?
            {
                accepts_loss = gate::typing_accepts(update, &dialog);
                if let (Some(attempt), Some(name)) =
                    (&work.attempt, gate::chosen_item(update, &dialog))
                {
                    let _ = attempt.control.set(name.to_owned());
                }
            }
        } else if let Some(name) = gate::clicked_name(update)
            && !is_explicit_query(name)
        {
            accepts_loss = work.review_button(Some(name), None).await?;
        }
        let entry = &work.entry;
        let floor = if node_review {
            Some("control")
        } else if accepts_loss {
            Some("loses_work")
        } else if mode == ExecutionMode::StepConfirm {
            Some("every_step")
        } else if matches!(
            entry,
            Some(TextEntryEvidence::UnknownFocus { .. } | TextEntryEvidence::Protected)
        ) || (matches!(entry, Some(TextEntryEvidence::Unavailable))
            && work.policy.requires_clear())
        {
            Some("password_check")
        } else if gate::single_backspace(update)
            && gate::editable(&work.capture(work.capture_request.clone()).await?)
        {
            None
        } else if let Some(asks) = self.runs(update, work).await? {
            asks.then_some("run_box")
        } else if gate::erases(update) {
            // In text it can only take away text.
            (!work.desktop.run_box(None).is_some_and(|open| open.field)
                && !matches!(
                    self.focus(work).await?,
                    Some(FocusKind::Search | FocusKind::Text | FocusKind::Field
                        | FocusKind::ExplorerSearch | FocusKind::ExplorerRename
                        | FocusKind::ExplorerAddress | FocusKind::ExplorerFolder)
                ))
            .then_some("delete")
        } else if gate::plain_space(update) && self.focus(work).await? == Some(FocusKind::Risky) {
            Some("control")
        } else if gate::typed_lines(update) {
            (!self.enter_is_routine(work, Some(update)).await?).then_some("text_enter")
        } else if matches!(update, Update::Ready(Action::Key { chord }) if gate::plain_enter(chord))
        {
            (!self.enter_is_routine(work, None).await?).then_some("enter")
        } else if gate::requires_review(update) {
            Some(gate::review_rule(update))
        } else {
            self.risky_label(update, work).await?.then_some("control")
        };
        // A decider never receives an opportunity to waive the mandatory floor.
        let rule = if floor.is_none() {
            let (editable, frame) = match update {
                Update::Ready(Action::Text(_)) if mode == ExecutionMode::Standard => {
                    // Focus evidence is optional: unavailable capture stays None (fail-closed)
                    // instead of aborting before execution or post-action verification.
                    let editable = match risk_capture(work).await {
                        Ok(obs) => Some(gate::editable(&obs)),
                        Err(ControlError::Desktop(_)) => None,
                        Err(error) => return Err(error),
                    };
                    (editable, None)
                }
                Update::Ready(Action::Click {
                    target: Target::Node(_),
                    ..
                }) => (None, Some(work.before().await?.frame)),
                Update::Ready(Action::Click {
                    target: Target::Point(_),
                    ..
                }) if self.visual_context && pointer_frame.is_none() => {
                    (None, Some(risk_capture(work).await?.frame))
                }
                _ => (None, pointer_frame),
            };
            let input = RiskInput {
                update: update.clone(),
                frame,
            };
            match work
                .decide(|decider, ctx| decider.risk_escalation_with_focus(ctx, input, editable))
                .await
            {
                Ok(RiskEscalation::Allow) => return Ok(AdmissionDecision::Allow),
                Ok(RiskEscalation::Review) | Err(ModelError::DeadlineExceeded) => {}
                Err(ModelError::Transport(_) | ModelError::Http { .. } | ModelError::Io { .. }) => {
                    tracing::warn!("risk_advice_unavailable");
                }
                Err(error) => return Err(error.into()),
            }
            "risk_advice"
        } else {
            work.decider_calls_saved += 1;
            floor.unwrap_or_default()
        };
        if let Some(attempt) = &work.attempt {
            let _ = attempt.rule.set(rule);
        }

        Ok(AdmissionDecision::Review {
            review_id: self.review_id,
        })
    }
}

impl super::ResolvedAction {
    pub(super) fn wait(frame: &super::Observation, delay: Duration) -> Self {
        Self {
            observation_id: frame.observation_id,
            bounds: frame.bounds,
            step: super::ResolvedStep::Wait(delay),
        }
    }
}
