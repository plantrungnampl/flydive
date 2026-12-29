use crate::overlay::{ReviewAction, ReviewPrompt};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewOrigin {
    PhysicalHud,
    PhysicalShortcut,
}

/// Evidence for one presentation of a review. Only control can mint it after
/// checking physical HUD activation or an exclusively consumed shortcut.
///
/// ```compile_fail
/// use flydive::control::{ReviewApproval, ReviewOrigin};
/// let _ = ReviewApproval {
///     review_id: 1,
///     presentation_id: 2,
///     origin: ReviewOrigin::PhysicalHud,
/// };
/// ```
pub struct ReviewApproval {
    review_id: u64,
    presentation_id: u64,
    origin: ReviewOrigin,
    proposal: ProposalOrigin,
    pub(super) still_source: Option<Box<Observation>>,
}

impl ReviewApproval {
    pub fn review_id(&self) -> u64 {
        self.review_id
    }

    pub fn presentation_id(&self) -> u64 {
        self.presentation_id
    }

    pub fn origin(&self) -> ReviewOrigin {
        self.origin
    }
}

pub(super) struct Pending {
    pub prompt: ReviewPrompt,
    pub update: Update,
    pub(super) pin: Option<ResolvedAction>,
    entry: Option<TextEntryEvidence>,
    pub(super) entry_watch: Option<BoxFuture<'static, ReviewRejection>>,
    origin: ProposalOrigin,
    tool: Option<String>,
    external: bool,
    exchange: Option<ExchangeRef>,
    pub(super) grant: Option<GrantLease>,
    options: SubmitOptions,
    pub(super) withdrawn: bool,
    /// Reserved for the interval between physical acceptance and dispatch.
    rechecking: bool,
    settle: Arc<Settle>,
    /// How long the card may stay open.
    pub(super) timeout: Duration,
    pub(super) shown: Option<Instant>,
}

/// How often in a row a changed screen may ask about the same step again.
const MAX_RECONFIRMS: u8 = 2;
/// How long the pointer must rest after an approval before the last check.
const POINTER_REST: Duration = Duration::from_millis(250);
/// How long an approved step waits for the user's hands before it gives up.
const SETTLE_LIMIT: Duration = Duration::from_secs(3);

/// What an approved step waits for: a resting pointer and a released Ctrl,
/// which would otherwise join the keys that FlyDive sends.
#[derive(Default)]
struct Settle(std::sync::Mutex<(Option<Instant>, bool)>);

impl Settle {
    async fn wait(&self) -> Result<(), ControlError> {
        let limit = Instant::now() + SETTLE_LIMIT;
        loop {
            let (moved, ctrl) = *self.0.lock().unwrap();
            let now = Instant::now();
            let rest = moved.map_or(now, |at| at + POINTER_REST);
            if rest <= now && !ctrl {
                return Ok(());
            }
            if now >= limit {
                return Err(ControlError::Blocked(Paused));
            }
            let next = if ctrl { now + POINTER_REST / 10 } else { rest };
            tokio::time::sleep_until(next.min(limit)).await;
        }
    }
}

impl Pending {
    pub(super) fn rechecking(&self) -> bool {
        self.rechecking
    }

    /// Where the outcome of this step goes once its card is settled.
    pub(super) fn destination(&mut self) -> Destination {
        Destination {
            options: std::mem::take(&mut self.options),
            still: matches!(self.update, Update::StillExport),
            tool: self.tool.take(),
            external: self.external,
            exchange: self.exchange,
            grant: self.grant.take(),
            ..Destination::new(self.origin.clone())
        }
    }

    pub(super) fn pointer_moved(&self) {
        self.settle.0.lock().unwrap().0 = Some(Instant::now());
    }

    pub(super) fn hold_ctrl(&self, down: bool) {
        self.settle.0.lock().unwrap().1 = down;
    }

    pub(super) fn withdraw(&mut self, id: Option<&str>) -> bool {
        // A model may withdraw its own proposal. The prompt belongs to the user.
        if let Some(tool) = &self.tool
            && id.is_none_or(|id| id == tool)
        {
            self.withdrawn = true;
            return true;
        }
        false
    }

    pub(super) fn matches_withdrawal(&self, tool: &ToolCall) -> bool {
        self.origin == tool.origin
            && self.exchange == tool.exchange
            && self.tool.as_ref() == Some(&tool.command_id)
    }
}

async fn check_entry(
    desktop: &dyn DesktopBackend,
    original: &TextEntryEvidence,
    policy: &Policy,
    attempt: &Attempt,
) -> Result<(), ReviewRejection> {
    TextEntryEvidence::with_probe(async {
        let live = desktop
            .text_entry_evidence()
            .await
            .map_err(|_| ReviewRejection::EntryBlocked)?;
        policy.check_entry(attempt, &live, original)
    })
    .await
}

impl Work {
    async fn recheck_entry(
        &self,
        original: Option<&TextEntryEvidence>,
    ) -> Result<(), ControlError> {
        let Some(original) = original else {
            return Ok(());
        };
        self.wait(async {
            check_entry(
                self.desktop.as_ref(),
                original,
                &self.policy,
                self.attempt.as_ref().unwrap(),
            )
            .await
            .map_err(ControlError::ReviewRejected)
        })
        .await
    }
}

impl Owner {
    pub(super) fn propose(
        &mut self,
        update: Update,
        mut reply: Destination,
        review_id: u64,
        entry: Option<TextEntryEvidence>,
    ) {
        if !self.permits(&reply.origin) {
            self.finish_step(reply, None, Ok(self.nack("Execution authority expired")));
            return;
        }
        let application = if let Some(TextEntryEvidence::UnknownFocus {
            application,
            window_id,
        }) = &entry
        {
            if self.config.unknown_text_focus != UnknownTextFocus::Confirm
                || application.trim().is_empty()
                || window_id.trim().is_empty()
            {
                self.review_observation = None;
                self.finish_step(
                    reply,
                    None,
                    Ok(ResultMsg::Failed("Text entry blocked".into())),
                );
                return;
            }
            Some(application.clone())
        } else {
            self.attempt
                .as_ref()
                .and_then(|a| a.resolved.get())
                .and_then(|pin| match &pin.step {
                    ResolvedStep::LaunchApp(id) => Some(id.clone()),
                    ResolvedStep::CloseWindow { window, .. } => window.app.clone(),
                    _ => None,
                })
        };
        let timeout = self.review_timeout(&reply);
        self.log_card();
        self.review_ctrl = false;
        self.revoke_connections(true);
        self.motion.clear();
        self.status.state = Reviewing;
        self.status.review_id = Some(review_id);
        let original_bounds = if reply.local() {
            self.client_observation.as_ref().or(self.last.as_ref())
        } else {
            self.last.as_ref()
        }
        .map(|o| o.bounds);
        // An overlay can outlive a session. Review numbers restart, presentations do not.
        static NEXT_PRESENTATION_ID: AtomicU64 = AtomicU64::new(1);
        let presentation_id =
            NEXT_PRESENTATION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut work = self.work();
        work.capture_request = self.target_capture(&reply);
        let mut details = gate::details(&update, application);
        let shown = Arc::make_mut(&mut details);
        shown.again = self.reconfirmed > 0;
        // "Click 52%, 34%" does not say what the user is asked to approve.
        if let Some(name) = self.attempt.as_ref().and_then(|a| a.control.get()) {
            shown.target = Some(name.clone());
        }
        if let Some((_, command)) = self.attempt.as_ref().and_then(|a| a.run.get())
            && !command.trim().is_empty()
        {
            shown.action = ReviewAction::Run {
                command: command.clone(),
            };
            shown.target = None;
        }
        let prompt = ReviewPrompt {
            presentation_id,
            review_id,
            // The overlay needs an absolute bound even during its first draw.
            // The owner only arms the operator timer when the pin is ready.
            deadline: work.ctx.deadline,
            details,
        };
        // Poll only while the card is idle. The owner still services takeover,
        // cancellation and the original deadline while AX is in flight.
        let entry_watch = entry.clone().map(|original| {
            let desktop = self.desktop.clone();
            let policy = self.policy.clone();
            let attempt = self.attempt.clone().unwrap();
            Box::pin(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if let Err(reason) =
                        check_entry(desktop.as_ref(), &original, &policy, &attempt).await
                    {
                        return reason;
                    }
                }
            }) as BoxFuture<'static, _>
        });
        self.pending = Some(Pending {
            prompt: prompt.clone(),
            update: update.clone(),
            pin: None,
            entry: entry.clone(),
            entry_watch,
            origin: reply.origin.clone(),
            tool: reply.tool.take(),
            external: reply.external,
            exchange: reply.exchange,
            grant: reply.grant.take(),
            options: reply.options,
            withdrawn: false,
            rechecking: false,
            settle: Default::default(),
            timeout,
            shown: None,
        });
        let mut scene = self.scene();
        let context = self.hud_context();
        self.job = Some(Box::pin(async move {
            let result = async {
                work.wait(hold::release(&work.desktop)).await?;
                let frame = work.capture(work.capture_request.clone()).await?;
                if let Some(TextEntryEvidence::UnknownFocus {
                    application,
                    window_id,
                }) = &entry
                    && !frame.active_window.as_ref().is_some_and(|window| {
                        window.app.as_ref() == Some(application) && window.id == *window_id
                    })
                {
                    return Err(ControlError::ReviewRejected(ReviewRejection::FocusChanged));
                }
                scene.bounds = frame.bounds;
                let pin = if let Some(pin) = work.attempt.as_ref().and_then(|a| a.resolved.get()) {
                    ResolvedAction {
                        observation_id: frame.observation_id,
                        ..pin.clone()
                    }
                } else if let Update::Ready(Action::Wait(delay)) = update {
                    ResolvedAction::wait(&frame, delay)
                } else {
                    work.resolve(&update, &frame, original_bounds.unwrap_or(frame.bounds))
                        .await?
                };
                if !gate::on_display(&pin, &frame.monitors) {
                    return Err(ControlError::InvalidRequest(
                        "Target outside captured display".into(),
                    ));
                }
                if let Some(a) = &work.attempt {
                    work.evaluate(&frame, &pin).await?;
                    a.progress.lock().unwrap().evidence.reviewed =
                        Some(work.target(&frame, None).await?.observation);
                }
                work.recheck_entry(entry.as_ref()).await?;
                work.present_review(scene, context, prompt, pin.preview(), timeout)
                    .await?;
                Ok(pin)
            }
            .await;
            (work, Completion::Proposed(reply, result))
        }));
    }

    /// A card for a step of the user's own request waits for them. Nobody but
    /// the user can approve it, and its target is checked again when they do.
    /// Anyone else submitting a step is waiting for the answer.
    pub(super) fn review_timeout(&self, reply: &Destination) -> Duration {
        let waits = self.model_step(reply)
            && self
                .command_origin
                .is_some_and(|o| o.can_remember() && o != CommandOrigin::Cli);
        if waits {
            self.config.review_timeout.max(self.config.max_task)
        } else {
            self.config.review_timeout
        }
    }

    /// Nobody answered. The step is dropped, but Resume can carry on the request.
    pub(super) async fn expire_review(&mut self) {
        self.status.pause_cause = Some(PauseCause::Review(ReviewRejection::Expired));
        self.pause_with_error("Confirmation expired. The action was cancelled.")
            .await;
    }

    pub(super) async fn cancel_review(&mut self, id: u64) -> Result<(), ControlError> {
        if self.status.review_id != Some(id) {
            return Err(ControlError::InvalidRequest("No matching review".into()));
        }
        let result = self.pause_for(PauseCause::Operator).await;
        // Cancel abandons the request. The Pause button only suspends it.
        self.context.clear_unfinished();
        self.forget_suspended().await;
        result
    }

    pub(super) fn finish_review(
        &mut self,
        approval: ReviewApproval,
        reply: Option<Destination>,
        result: Result<ResultMsg, ControlError>,
    ) {
        self.finalize_active_step(&result);
        let outcome_result = result.map_err(Arc::new);
        // The original submitter has already received its Nack. The brain and
        // instant command consume the same message as an unreviewed action.
        let mut message = match &outcome_result {
            Ok(message) => message.clone(),
            Err(error) => ResultMsg::Failed(error.step_reason()),
        };
        if let Some(mut run) = self.block.take()
            && let std::ops::ControlFlow::Break(block_msg) =
                run.advance(Ok(message.clone()), self.status.state)
        {
            message = block_msg;
        }
        if let Some(reply) = reply {
            self.respond(reply, Ok(message));
        }
        let _ = self.outcomes.send((approval.review_id(), outcome_result));
    }

    /// The model proposed this step for the user's own request, so it can be
    /// told that the screen changed. Any other submitter gets a pause.
    pub(super) fn model_step(&self, reply: &Destination) -> bool {
        reply.tool.is_some()
            && !reply.external
            && !reply.still
            && !self.instant_turn
            && self.dialogue.is_some()
    }

    /// The same, for the step on the open card, which holds the tool call.
    pub(super) fn reviews_model_step(&self) -> bool {
        !self.instant_turn
            && self.dialogue.is_some()
            && self
                .pending
                .as_ref()
                .is_some_and(|card| card.tool.is_some() && !card.external)
    }

    /// The same window is in front and only its surroundings or title changed.
    /// A point inside a changed area may now mean something else.
    fn may_ask_again(&self, pin: &ResolvedAction) -> bool {
        // Explorer starts a search while typing and repaints its list. A
        // previous Enter may now open the selected result. Replan, never
        // automatically re-present it or carry the previous approval forward.
        if matches!(&pin.step, ResolvedStep::Key { chord } if gate::plain_enter(chord))
            && self.last.as_ref().is_some_and(interaction::explorer)
        {
            return false;
        }
        let spatial = matches!(
            pin.step,
            ResolvedStep::Move(_)
                | ResolvedStep::Click { .. }
                | ResolvedStep::Drag { .. }
                | ResolvedStep::Scroll { .. }
        );
        let drift = self
            .attempt
            .as_ref()
            .and_then(|a| a.progress.lock().unwrap().drift);
        self.reconfirmed < MAX_RECONFIRMS
            && self.block.is_none()
            && match drift {
                Some(gate::Drift::WholeWindow | gate::Drift::WholeScreen) => true,
                Some(gate::Drift::WindowTitle) => !spatial,
                _ => false,
            }
    }

    /// Close the spent approval and run the step through admission again, with
    /// a fresh capture, a new attempt and a new card.
    async fn ask_again(&mut self, approval: ReviewApproval, reply: Destination, update: Update) {
        self.reconfirmed += 1;
        let result = Ok(ResultMsg::Failed(
            crate::ui_copy::ERR_DRIFT_CANCELLED.into(),
        ));
        if let Some(attempt) = &self.attempt {
            attempt.refuse(RefusalCode::StaleTarget);
        }
        self.settle_attempt(&result);
        let _ = self
            .outcomes
            .send((approval.review_id(), result.map_err(Arc::new)));
        self.status.next_seq += 1;
        self.status.state = Running;
        self.present_or_report().await;
        self.admit(update, reply);
    }

    /// Tell the model that an approved step was not carried out. The request
    /// goes on, and the model proposes the step again if it still fits.
    pub(super) async fn return_to_model(
        &mut self,
        approval: Option<ReviewApproval>,
        reply: Destination,
    ) {
        self.reconfirmed = 0;
        let mut reason = crate::ui_copy::ERR_STEP_NOT_DONE;
        if self.elevated_target() {
            reason = crate::ui_copy::ERR_ELEVATED_WINDOW;
        } else if let Some(attempt) = &self.attempt {
            attempt.refuse(RefusalCode::StaleTarget);
        }
        self.status.state = Running;
        self.status.review_id = None;
        self.present_or_report().await;
        self.finish_step(reply, approval, Ok(ResultMsg::Failed(reason.into())));
    }

    /// The step aims at a window that refuses our input.
    pub(super) fn elevated_target(&self) -> bool {
        self.attempt.as_ref().is_some_and(|attempt| {
            attempt.progress.lock().unwrap().refusal == Some(RefusalCode::ElevatedWindow)
        })
    }

    pub(super) async fn reject_review(&mut self, reason: ReviewRejection) -> ResultMsg {
        let ended = matches!(
            reason,
            ReviewRejection::Expired | ReviewRejection::Withdrawn
        );
        if ended || !self.pause_for_open_prompt().await {
            let _ = self.pause_for(PauseCause::Review(reason)).await;
        }
        let message = match reason {
            ReviewRejection::Withdrawn => "Tool call cancelled before confirmation",
            ReviewRejection::Expired => "Review expired",
            ReviewRejection::AuthorityLost => "Execution authority expired",
            _ => crate::ui_copy::ERR_DRIFT_CANCELLED,
        };
        ResultMsg::Failed(message.into())
    }

    async fn refuse_withdrawn(&mut self, approval: ReviewApproval) {
        let failure = self.reject_review(ReviewRejection::Withdrawn).await;
        self.finish_review(approval, None, Ok(failure));
    }

    pub(super) async fn activate_review(&mut self, id: u64, origin: ReviewOrigin) {
        if origin == ReviewOrigin::PhysicalShortcut
            && !self.desktop.capabilities().keyboard_confirmation
        {
            self.report_error("Keyboard confirmation unavailable. Click Confirm on the desktop.");
            return;
        }
        let Some(pending) = self.pending.as_ref().filter(|pending| {
            pending.prompt.review_id == id
                && Instant::now() < pending.prompt.deadline
                && self.permits(&pending.origin)
                && self.intervention_available()
        }) else {
            let _ = self.outcomes.send((
                id,
                Err(Arc::new(ControlError::InvalidRequest(
                    "No matching review".into(),
                ))),
            ));
            return;
        };
        // The first eligible activation owns recheck. Cancel remains independent.
        if self.job.is_some() {
            return;
        }
        let approval = ReviewApproval {
            review_id: id,
            presentation_id: pending.prompt.presentation_id,
            origin,
            proposal: pending.origin.clone(),
            still_source: self
                .last
                .as_ref()
                .filter(|_| matches!(pending.update, Update::StillExport))
                .cloned()
                .map(Box::new),
        };
        if pending.withdrawn {
            self.refuse_withdrawn(approval).await;
            return;
        }
        let Some(pin) = pending.pin.clone() else {
            return;
        };
        let entry = pending.entry.clone();
        let settle = pending.settle.clone();
        let baseline = (pin.observation_id, pin.bounds);
        let mut work = self.work();
        let nodes = work.semantic.as_ref().map(|_| pending.update.clone());
        let mut scene = self.scene();
        scene.pill = PillState::Running;
        let context = self.hud_context();
        self.motion.clear();
        let limit = Instant::now() + self.config.review_timeout;
        let pending = self.pending.as_mut().unwrap();
        pending.rechecking = true;
        // Nothing polls the watch from here on. Kept, a check that it had begun
        // would hold the only slot and every recheck below would be refused.
        pending.entry_watch = None;
        // The wait for the user is over. The checks do not get an hour.
        pending.prompt.deadline = pending.prompt.deadline.min(limit);
        self.job = Some(Box::pin(async move {
            let result = async {
                let Some(before) = work
                    .last
                    .clone()
                    .filter(|o| (o.observation_id, o.bounds) == baseline)
                else {
                    return Err(ControlError::ReviewRejected(
                        ReviewRejection::EvidenceUnavailable,
                    ));
                };
                let after = work.refresh_review(&before, &pin).await?;
                if let Some(update) = nodes {
                    work.check_nodes(&update, &after, Some(&before))
                        .await
                        .map_err(|code| {
                            work.attempt.as_ref().unwrap().refuse(code);
                            ControlError::ReviewRejected(if code == RefusalCode::ProtectedEntry {
                                ReviewRejection::EntryBlocked
                            } else {
                                ReviewRejection::TargetChanged
                            })
                        })?;
                }
                work.recheck_policy_target(&after).await?;
                work.recheck_entry(entry.as_ref()).await?;
                // The card stays up, so its Enter still cannot reach the app.
                work.wait(settle.wait()).await?;
                work.wait(work.overlay.present_hud(scene, context)).await?;
                // Keep the original evidence, withdrawal and deadline live
                // through the last capture, before handing off to execution.
                let fresh = work.refresh_review(&before, &pin).await?;
                work.recheck_policy_target(&fresh).await?;
                if let Some(a) = &work.attempt {
                    a.progress.lock().unwrap().evidence.rechecked =
                        Some(work.target(&fresh, None).await?.observation);
                }
                work.recheck_entry(entry.as_ref()).await
            }
            .await;
            (work, Completion::Rechecked(approval, result))
        }));
    }

    pub(super) async fn rechecked(
        &mut self,
        approval: ReviewApproval,
        result: Result<(), ControlError>,
    ) {
        let mut pending = self
            .pending
            .take()
            .expect("recheck belongs to active review");
        // A withdrawal can also arrive during the asynchronous screen capture.
        if pending.withdrawn {
            self.refuse_withdrawn(approval).await;
            return;
        }
        let reply = pending.destination();
        self.status.review_id = None;
        if let Some(shown) = pending.shown {
            self.exclude_from_turn(shown.elapsed());
        }
        let pin = pending
            .pin
            .expect("only a presented review can be approved");
        let reason = match result {
            Ok(()) if Instant::now() >= pending.prompt.deadline => ReviewRejection::Expired,
            Ok(())
                if !self.permits(&approval.proposal)
                    || approval.proposal != reply.origin
                    || !self.intervention_available()
                    || approval.presentation_id() != pending.prompt.presentation_id =>
            {
                ReviewRejection::AuthorityLost
            }
            Ok(()) => {
                self.review_fact(approval.review_id(), ReviewDisposition::Accepted);
                if reply.external {
                    self.remote
                        .transition(crate::host::ExternalTurnState::Executing);
                }
                self.status.state = Running;
                self.execute(pending.update, reply, Some((approval, pin, pending.entry)));
                return;
            }
            Err(ControlError::ReviewRejected(reason)) => reason,
            // The user is still using the mouse. Nothing was carried out.
            Err(error @ ControlError::Blocked(Paused)) => {
                self.begin_takeover(InputSource::Physical, "motion", true);
                let _ = self.pause_for(PauseCause::PhysicalTakeover).await;
                self.finish_review(approval, Some(reply), Err(error));
                return;
            }
            Err(error) => {
                if !self.pause_for_open_prompt().await {
                    self.report_error(&error);
                    let _ = self
                        .pause_for(PauseCause::Review(ReviewRejection::EvidenceUnavailable))
                        .await;
                }
                let result = Err(error);
                self.log_failure(&result);
                self.finish_review(approval, Some(reply), result);
                return;
            }
        };
        self.review_fact(approval.review_id(), ReviewDisposition::Rejected(reason));
        self.log_rejection(reason);
        if reason.screen_changed() && self.model_step(&reply) {
            if self.may_ask_again(&pin) {
                self.ask_again(approval, reply, pending.update).await;
            } else {
                self.return_to_model(Some(approval), reply).await;
            }
            return;
        }
        let mut node_refusal = None;
        if let Some(a) = &self.attempt {
            let code = a
                .progress
                .lock()
                .unwrap()
                .refusal
                .unwrap_or(RefusalCode::StaleTarget);
            if a.semantic.is_some()
                && matches!(
                    reason,
                    ReviewRejection::FocusChanged
                        | ReviewRejection::DisplayChanged
                        | ReviewRejection::TargetChanged
                        | ReviewRejection::EntryBlocked
                )
            {
                node_refusal = Some(ResultMsg::Failed(code.label().into()));
            }
            a.refuse(code);
        }
        let failure = self.reject_review(reason).await;
        let result = Ok(node_refusal.unwrap_or(failure));
        self.log_failure(&result);
        self.finish_review(approval, Some(reply), result);
    }
}
