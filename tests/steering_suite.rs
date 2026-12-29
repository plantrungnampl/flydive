//! A new command keeps the interrupted request, and an accidental pointer move
//! continues by itself. Requests are read off the wire of a chat Brain.
#[path = "models_motor_fixtures.rs"]
pub mod fixture;
#[path = "control_support.rs"]
pub mod support;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use flydive::{
    audio::{AudioBackend, AudioError, Pcm},
    control::*,
    desktop::{InputKind, MouseButton},
    i18n::MsgKey,
    models::{BrainEvent, ModelBundle, NoopDecider, brain},
    overlay::{OverlayEvent, ReviewActivation, ReviewPrompt},
};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::BoxStream};
use serde_json::{Value, json};
use support::*;
use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

const FIRST: &str = "open the quarterly report";
const SECOND: &str = "use the blue template";
const HINT: &str = "Earlier user request";

/// Scripted chat endpoint. Once the script is empty it leaves the caller waiting.
struct Chat {
    requests: Arc<Mutex<Vec<Value>>>,
    replies: Arc<Mutex<Vec<Value>>>,
    url: String,
}

fn tool(name: &str, arguments: Value) -> Value {
    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call","type":"function",
        "function":{"name":name,"arguments":arguments.to_string()}}]},"finish_reason":"tool_calls"}]})
}

fn done() -> Value {
    json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]})
}

impl Chat {
    async fn new(replies: impl IntoIterator<Item = Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut replies: Vec<_> = replies.into_iter().collect();
        replies.reverse();
        let chat = Self {
            requests: Default::default(),
            replies: Arc::new(Mutex::new(replies)),
            url: format!("http://{}", listener.local_addr().unwrap()),
        };
        let (requests, replies) = (chat.requests.clone(), chat.replies.clone());
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = fixture::request(&mut socket).await;
                requests.lock().unwrap().push(request.body);
                let reply = replies.lock().unwrap().pop();
                let Some(reply) = reply else {
                    held.push(socket);
                    continue;
                };
                if let Some(fault) = reply["fault"].as_str() {
                    let _ = socket.write_all(fault.as_bytes()).await;
                    continue;
                }
                let body = format!("data: {reply}\n\ndata: [DONE]\n\n");
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
            }
        });
        chat
    }

    fn reply(&self, reply: Value) {
        self.replies.lock().unwrap().insert(0, reply);
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The nth request, counted from one.
    async fn nth(&self, n: usize) -> Value {
        until(|| self.count() >= n).await;
        self.requests.lock().unwrap()[n - 1].clone()
    }
}

async fn until(condition: impl Fn() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition timed out");
}

async fn until_state(control: &ControlHandle, state: SessionState) {
    timeout(Duration::from_secs(5), async {
        while control.status().await.unwrap().state != state {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("state transition timed out");
}

fn text(request: &Value) -> String {
    request["messages"].to_string()
}

fn has_image(request: &Value) -> bool {
    text(request).contains("data:image/jpeg")
}

/// Every tool call sent back has its result, and no result stands alone.
fn assert_paired(request: &Value) {
    let messages = request["messages"].as_array().unwrap();
    let mut open = Vec::new();
    for message in messages {
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            open.push(call["id"].clone());
        }
        if message["role"] == "tool" {
            let id = &message["tool_call_id"];
            let at = open.iter().position(|call| call == id).expect("orphan");
            open.remove(at);
        }
    }
    assert!(open.is_empty(), "unanswered calls: {open:?}");
}

struct Desk {
    io: Arc<Harness>,
    chat: Chat,
    control: ControlHandle,
}

impl Desk {
    async fn new(secs: u16, replies: impl IntoIterator<Item = Value>) -> Self {
        Self::with(
            ControlConfig {
                auto_resume_secs: secs,
                ..config()
            },
            replies,
        )
        .await
    }

    async fn with(config: ControlConfig, replies: impl IntoIterator<Item = Value>) -> Self {
        Self::with_audio(config, replies, None).await
    }

    async fn with_audio(
        config: ControlConfig,
        replies: impl IntoIterator<Item = Value>,
        audio: Option<Arc<dyn AudioBackend>>,
    ) -> Self {
        let io = Arc::new(Harness::default());
        let chat = Chat::new(replies).await;
        let mut profile = fixture::profile("deepseek-chat", Some(chat.url.clone()));
        profile.model = Some("chat".into());
        let control = start_control(
            config,
            io.clone(),
            io.clone(),
            audio,
            ModelBundle {
                decider: Arc::new(NoopDecider),
                speech: io.clone(),
                brain: brain::build(&profile, Some("key")).unwrap(),
                motor: io.clone(),
                verify: io.clone(),
                capabilities: io.capabilities,
            },
        )
        .await
        .unwrap();
        Self { io, chat, control }
    }

    /// Start the first command and wait until the Brain holds `requests`.
    async fn begin(&self, requests: usize) {
        self.control.command(FIRST.into()).await.unwrap();
        self.chat.nth(requests).await;
    }

    fn nudge(&self) {
        self.io.physical(InputKind::Motion { dx: 40., dy: 0. });
    }

    fn press(&self, key: &str) {
        self.io.physical(InputKind::Key {
            key: key.into(),
            pressed: true,
        });
    }

    fn release(&self, key: &str) {
        self.io.physical(InputKind::Key {
            key: key.into(),
            pressed: false,
        });
    }

    fn mouse(&self, pressed: bool) {
        self.io.physical(InputKind::Button {
            button: MouseButton::Left,
            pressed,
            on_overlay: false,
        });
    }

    fn announces_restart(&self) -> bool {
        *self.io.notice.lock().unwrap() == Some(MsgKey::PauseAutoResume)
    }

    async fn paused(&self) {
        until_state(&self.control, SessionState::Paused).await;
    }

    async fn next(&self, command: &str) -> Value {
        let seen = self.chat.count();
        self.control.command(command.into()).await.unwrap();
        self.chat.nth(seen + 1).await
    }

    /// Longer than the one-second wait these tests configure.
    async fn assert_stays_paused(&self) {
        let seen = self.chat.count();
        tokio::time::sleep(Duration::from_millis(1_400)).await;
        assert_eq!(self.chat.count(), seen);
        let state = self.control.status().await.unwrap().state;
        assert_eq!(state, SessionState::Paused);
    }
}

fn click() -> Value {
    tool("click", json!({"target":"Save"}))
}

#[tokio::test]
async fn a_command_sent_midway_carries_the_request_it_interrupts() {
    let desk = Desk::new(0, [tool("wait", json!({"ms":1}))]).await;
    desk.begin(2).await;
    assert!(!text(&desk.chat.nth(1).await).contains(HINT));

    let request = desk.next(SECOND).await;
    let sent = text(&request);
    assert!(sent.contains(FIRST) && sent.contains(SECOND) && sent.contains(HINT));
    assert!(has_image(&request));
    assert_paired(&request);

    // A third command still sees both, in order.
    let sent = text(&desk.next("then save it").await);
    let at = |part: &str| sent.find(part).unwrap();
    assert!(at("then save it") < at(FIRST) && at(FIRST) < at(SECOND));
}

#[tokio::test]
async fn landed_actions_are_named_without_their_coordinates() {
    let desk = Desk::new(0, [click()]).await;
    desk.begin(2).await;
    let sent = text(&desk.next(SECOND).await);
    assert!(
        sent.contains(r#"actions carried out: [\"click\"]"#),
        "{sent}"
    );
}

#[tokio::test]
async fn the_command_box_keeps_the_request_it_interrupts() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.io.hud.push(OverlayEvent::BeginEdit);
    until_state(&desk.control, SessionState::Editing).await;
    desk.io.hud.push(OverlayEvent::SubmitCommand(SECOND.into()));
    let request = desk.chat.nth(2).await;
    let sent = text(&request);
    assert!(sent.contains(FIRST) && sent.contains(SECOND) && sent.contains(HINT));
    assert_paired(&request);
}

#[tokio::test]
async fn a_finished_turn_forgets_the_earlier_request() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.chat.reply(done());
    assert!(text(&desk.next(SECOND).await).contains(HINT));
    until_state(&desk.control, SessionState::Ready).await;
    let sent = text(&desk.next("something else").await);
    assert!(!sent.contains(HINT) && !sent.contains(FIRST));
}

#[tokio::test]
async fn escape_stop_and_reset_forget_the_request() {
    for way in ["escape", "stop", "reset"] {
        let desk = Desk::new(1, []).await;
        desk.begin(1).await;
        match way {
            "escape" => desk.press("Escape"),
            "stop" => desk.io.hud.push(OverlayEvent::StopClicked),
            _ => {
                desk.control
                    .reset_session(SessionResetReason::UserRequested)
                    .await
                    .unwrap();
            }
        }
        match way {
            "escape" => desk.paused().await,
            "stop" => until_state(&desk.control, SessionState::Terminated).await,
            _ => until_state(&desk.control, SessionState::Ready).await,
        }
        desk.control.resume().await.unwrap();
        let sent = text(&desk.next(SECOND).await);
        assert!(!sent.contains(FIRST), "{way}: {sent}");
    }
}

/// Keys that the test desktop takes without changing its screen.
fn no_effect(count: usize) -> Vec<Value> {
    ["Right", "Left", "Up", "Down"]
        .iter()
        .cycle()
        .take(count)
        .map(|key| tool("key", json!({"chord":[key]})))
        .collect()
}

/// Stop the first command without the user giving it up.
async fn stopped(way: &str) -> Desk {
    let replies = if way == "no progress" {
        no_effect(6)
    } else {
        vec![]
    };
    let mut settings = ControlConfig {
        auto_resume_secs: 1,
        ..config()
    };
    if way == "time limit" {
        settings.model_timeout = Duration::from_millis(700);
    }
    let desk = Desk::with(settings, replies).await;
    desk.begin(1).await;
    if way == "pause" {
        desk.control.pause().await.unwrap();
    }
    desk.paused().await;
    let cause = desk.control.status().await.unwrap().pause_cause;
    let expected = match way {
        "pause" => Some(PauseCause::Operator),
        "no progress" => Some(PauseCause::NoProgress),
        _ => None,
    };
    assert_eq!(cause, expected, "{way}");
    desk
}

#[tokio::test]
async fn a_pause_a_stall_and_a_time_out_keep_the_request() {
    for (way, cause) in [
        ("pause", "by the user"),
        ("no progress", "because it made no progress"),
        ("time limit", "because it ran out of time"),
    ] {
        let desk = stopped(way).await;
        // Only the user may start it again.
        desk.assert_stays_paused().await;
        desk.control.resume().await.unwrap();
        let sent = text(&desk.next(SECOND).await);
        assert!(sent.contains(FIRST) && sent.contains(HINT), "{way}: {sent}");

        let desk = stopped(way).await;
        let sent = desk.carry_on().await;
        assert!(sent.contains(cause), "{way}: {sent}");

        let desk = stopped(way).await;
        desk.press("Escape");
        until(|| *desk.io.notice.lock().unwrap() != Some(MsgKey::PauseResumable)).await;
        desk.assert_nothing_to_carry_on().await;
        assert!(!text(&desk.next(SECOND).await).contains(FIRST), "{way}");
    }
}

#[tokio::test]
async fn another_model_error_still_drops_the_request() {
    let desk = Desk::new(1, [json!({"error":{"message":"no"}})]).await;
    desk.begin(1).await;
    desk.paused().await;
    desk.assert_nothing_to_carry_on().await;
    desk.control.resume().await.unwrap();
    assert!(!text(&desk.next(SECOND).await).contains(FIRST));
}

#[tokio::test]
async fn a_cancelled_card_forgets_the_request() {
    let desk = enter_card().await;
    let id = desk.control.status().await.unwrap().review_id.unwrap();
    desk.control.cancel_review(id).await.unwrap();
    desk.paused().await;
    desk.control.resume().await.unwrap();
    assert!(!text(&desk.next(SECOND).await).contains(FIRST));
}

#[tokio::test]
async fn a_click_takeover_keeps_the_request_for_the_next_command() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.io.physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    desk.paused().await;
    desk.assert_stays_paused().await;
    desk.control.resume().await.unwrap();
    assert!(text(&desk.next(SECOND).await).contains(FIRST));
}

#[tokio::test]
async fn an_external_client_never_sees_the_local_request() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    let control = desk.control.clone();
    let task = tokio::spawn(async move {
        control
            .command_with_origin(CommandOrigin::Mcp, SECOND.into())
            .await
    });
    let sent = text(&desk.chat.nth(2).await);
    assert!(sent.contains(SECOND) && !sent.contains(FIRST));
    task.abort();
}

#[tokio::test]
async fn a_nudge_continues_once_the_pointer_is_still() {
    let desk = Desk::new(1, [click()]).await;
    desk.begin(2).await;
    let captures = desk.io.captures.load(Ordering::SeqCst);
    desk.nudge();
    desk.paused().await;
    until(|| desk.announces_restart()).await;

    // Every further movement restarts the wait.
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        desk.nudge();
    }
    assert_eq!(desk.chat.count(), 2);

    let request = desk.chat.nth(3).await;
    let sent = text(&request);
    assert!(sent.contains(FIRST) && sent.contains("already started"));
    assert!(
        sent.contains(r#"carried out so far: [\"click\"]"#),
        "{sent}"
    );
    assert!(!sent.contains(HINT) && has_image(&request));
    assert_paired(&request);
    assert!(desk.io.captures.load(Ordering::SeqCst) > captures);
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    assert_eq!(desk.chat.count(), 3);
    until_state(&desk.control, SessionState::Running).await;
}

#[tokio::test]
async fn moving_the_mouse_does_not_pause_a_pointer_of_its_own() {
    let desk = Desk::new(0, []).await;
    desk.io.own_pointer.store(true, Ordering::Relaxed);
    desk.begin(1).await;
    for _ in 0..5 {
        desk.nudge();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let state = desk.control.status().await.unwrap().state;
    assert_eq!(state, SessionState::Running);
    // While it holds a button, a move could end up in the same drag.
    desk.io.own_pointer.store(false, Ordering::Relaxed);
    desk.nudge();
    desk.paused().await;

    let desk = Desk::new(0, []).await;
    desk.io.own_pointer.store(true, Ordering::Relaxed);
    desk.begin(1).await;
    desk.mouse(true);
    desk.paused().await;
}

#[tokio::test]
async fn auto_resume_is_off_unless_configured() {
    assert_eq!(ControlConfig::default().auto_resume_secs, 0);
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;
}

#[tokio::test]
async fn using_the_computer_only_suspends_the_task() {
    let uses: [fn(&Desk); 3] = [
        |desk| {
            desk.mouse(true);
            desk.mouse(false);
        },
        |desk| desk.io.physical(InputKind::Scroll { delta: 1 }),
        |desk| {
            desk.press("a");
            desk.release("a");
        },
    ];
    for user in uses {
        let desk = Desk::new(1, []).await;
        desk.begin(1).await;
        user(&desk);
        desk.paused().await;
        until(|| desk.announces_restart()).await;
        let request = desk.chat.nth(2).await;
        assert!(text(&request).contains(FIRST));
        assert!(has_image(&request));
        until_state(&desk.control, SessionState::Running).await;
    }
}

#[tokio::test]
async fn each_use_of_the_computer_starts_the_wait_again() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        desk.press("a");
        desk.release("a");
    }
    assert_eq!(desk.chat.count(), 1);
    desk.chat.nth(2).await;
}

#[tokio::test]
async fn a_held_button_or_key_is_not_quiet() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.mouse(true);
    desk.paused().await;
    desk.nudge();
    desk.assert_stays_paused().await;
    desk.press("shift");
    desk.assert_stays_paused().await;
    desk.release("shift");
    desk.chat.nth(2).await;
}

#[tokio::test]
async fn characters_from_an_input_method_count_as_typing() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    desk.io.external(InputKind::Key {
        key: "a".into(),
        pressed: false,
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(desk.chat.count(), 1);
    desk.chat.nth(2).await;
}

#[tokio::test]
async fn escape_during_the_wait_drops_the_request() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.mouse(true);
    desk.mouse(false);
    desk.paused().await;
    desk.press("Escape");
    desk.release("Escape");
    desk.assert_stays_paused().await;
    assert!(!desk.announces_restart());
    desk.control.resume().await.unwrap();
    assert!(!text(&desk.next(SECOND).await).contains(FIRST));
}

#[tokio::test]
async fn input_over_a_confirmation_card_waits_for_the_user() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        execution_mode: ExecutionMode::StepConfirm,
        ..config()
    };
    let desk = Desk::with(settings, [click()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    desk.press("a");
    desk.release("a");
    desk.paused().await;
    desk.assert_stays_paused().await;
    assert!(desk.io.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_explicit_pause_or_resume_ends_the_wait() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.control.pause().await.unwrap();
    desk.assert_stays_paused().await;

    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.control.resume().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_400)).await;
    assert_eq!(desk.chat.count(), 1);
}

#[tokio::test]
async fn an_approved_step_is_never_followed_by_an_automatic_restart() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        execution_mode: ExecutionMode::StepConfirm,
        ..config()
    };
    let desk = Desk::with(settings, [click()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    desk.io.confirm(desk.io.last_review().review_id);
    desk.chat.nth(2).await;
    let applied = desk.io.applied.lock().unwrap().len();
    assert!(applied > 0);
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;
    assert_eq!(desk.io.applied.lock().unwrap().len(), applied);
}

#[tokio::test]
async fn a_restart_asks_for_confirmation_again() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        execution_mode: ExecutionMode::StepConfirm,
        ..config()
    };
    let desk = Desk::with(settings, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.chat.reply(click());
    desk.chat.nth(2).await;
    until_state(&desk.control, SessionState::Reviewing).await;
    assert!(desk.io.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn callers_that_were_told_it_stopped_do_not_restart() {
    for origin in [CommandOrigin::Mcp, CommandOrigin::Cli] {
        let desk = Desk::new(1, []).await;
        let control = desk.control.clone();
        let command =
            tokio::spawn(async move { control.command_with_origin(origin, FIRST.into()).await });
        desk.chat.nth(1).await;
        desk.nudge();
        desk.paused().await;
        assert_eq!(command.await.unwrap().unwrap(), CommandOutcome::Cancelled);
        desk.assert_stays_paused().await;
    }
}

#[tokio::test]
async fn ten_restarts_without_an_action_wait_for_the_user() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    for n in 2..=11 {
        desk.nudge();
        desk.paused().await;
        desk.chat.nth(n).await;
    }
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;

    // A command the user sends starts a new allowance.
    desk.control.resume().await.unwrap();
    desk.next(SECOND).await;
    desk.nudge();
    desk.paused().await;
    desk.chat.nth(13).await;
}

#[tokio::test]
async fn a_landed_action_renews_the_restarts() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    let mut seen = 1;
    for round in 0..12 {
        desk.nudge();
        desk.paused().await;
        if round == 5 {
            desk.chat.reply(click());
            seen += 1;
        }
        seen += 1;
        desk.chat.nth(seen).await;
    }
}

#[tokio::test]
async fn a_typed_redirect_gets_a_full_turn() {
    let settings = ControlConfig {
        model_timeout: Duration::from_secs(2),
        ..config()
    };
    let desk = Desk::with(settings, []).await;
    desk.begin(1).await;
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    desk.next(SECOND).await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let state = desk.control.status().await.unwrap().state;
    assert_eq!(state, SessionState::Running);
    desk.paused().await;
}

#[tokio::test]
async fn changing_the_mode_ends_the_wait() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.control
        .set_execution_mode(ExecutionMode::Guide)
        .await
        .unwrap();
    desk.assert_stays_paused().await;
}

#[tokio::test]
async fn pausing_during_the_wait_keeps_the_request() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.control.pause().await.unwrap();
    desk.assert_stays_paused().await;
    desk.control.resume().await.unwrap();
    assert!(text(&desk.next(SECOND).await).contains(FIRST));
}

/// Cleanup after an interruption fails on this sink.
struct Stuck(Arc<AtomicBool>);

impl AudioBackend for Stuck {
    fn capture_16k(&self) -> BoxStream<'static, Result<Pcm, AudioError>> {
        futures::stream::pending().boxed()
    }

    fn play_24k(&self, _: Pcm) -> BoxFuture<'_, Result<(), AudioError>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn flush_playback(&self) -> BoxFuture<'_, Result<(), AudioError>> {
        let stuck = self.0.load(Ordering::SeqCst);
        futures::future::ready(if stuck {
            Err(AudioError::Unavailable("stuck".into()))
        } else {
            Ok(())
        })
        .boxed()
    }

    fn is_playing(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn a_failed_cleanup_forgets_the_request_and_does_not_restart() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        ..config()
    };
    let stuck = Arc::new(AtomicBool::new(false));
    let audio = Arc::new(Stuck(stuck.clone()));
    let desk = Desk::with_audio(settings, [], Some(audio)).await;
    desk.begin(1).await;
    stuck.store(true, Ordering::SeqCst);
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;
    stuck.store(false, Ordering::SeqCst);
    desk.control.resume().await.unwrap();
    assert!(!text(&desk.next(SECOND).await).contains(FIRST));
}

/// A sink that never finishes the clip it was given.
struct Endless(Arc<AtomicBool>);

impl AudioBackend for Endless {
    fn capture_16k(&self) -> BoxStream<'static, Result<Pcm, AudioError>> {
        futures::stream::pending().boxed()
    }

    fn play_24k(&self, _: Pcm) -> BoxFuture<'_, Result<(), AudioError>> {
        self.0.store(true, Ordering::SeqCst);
        futures::future::pending().boxed()
    }

    fn flush_playback(&self) -> BoxFuture<'_, Result<(), AudioError>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn is_playing(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_nudge_over_the_spoken_answer_does_not_repeat_the_request() {
    let io = Arc::new(Harness::default());
    let playing = Arc::new(AtomicBool::new(false));
    let control = start_control(
        ControlConfig {
            auto_resume_secs: 1,
            ..config()
        },
        io.clone(),
        io.clone(),
        Some(Arc::new(Endless(playing.clone()))),
        ModelBundle {
            decider: Arc::new(NoopDecider),
            speech: io.clone(),
            brain: io.clone(),
            motor: io.clone(),
            verify: io.clone(),
            capabilities: io.capabilities,
        },
    )
    .await
    .unwrap();
    control.command(FIRST.into()).await.unwrap();
    until(|| !io.brains.lock().unwrap().is_empty()).await;
    let brain = io.brains.lock().unwrap()[0].1.clone();
    brain.unbounded_send(BrainEvent::Audio(vec![1])).unwrap();
    until(|| playing.load(Ordering::SeqCst)).await;
    brain.unbounded_send(BrainEvent::Finished).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    io.physical(InputKind::Motion { dx: 40., dy: 0. });
    until_state(&control, SessionState::Paused).await;
    tokio::time::sleep(Duration::from_millis(1_400)).await;
    assert_eq!(io.brains.lock().unwrap().len(), 1);
    let state = control.status().await.unwrap().state;
    assert_eq!(state, SessionState::Paused);
}

/// Open the command box while nothing runs, then click elsewhere on the screen.
async fn close_idle_box(desk: &Desk) {
    desk.io.hud.push(OverlayEvent::BeginEdit);
    until_state(&desk.control, SessionState::Editing).await;
    let seen = desk.chat.count();
    desk.mouse(true);
    desk.mouse(false);
    desk.io.hud.push(OverlayEvent::CancelEdit);
    until_state(&desk.control, SessionState::Ready).await;
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let state = desk.control.status().await.unwrap().state;
    assert_eq!(state, SessionState::Ready);
    assert_eq!(desk.chat.count(), seen);
    assert!(!desk.announces_restart());
}

#[tokio::test]
async fn closing_the_idle_box_changes_nothing_about_a_later_takeover() {
    let desk = Desk::new(1, []).await;
    close_idle_box(&desk).await;
    desk.begin(1).await;
    desk.mouse(true);
    desk.mouse(false);
    desk.paused().await;
    assert!(text(&desk.chat.nth(2).await).contains(FIRST));
    until_state(&desk.control, SessionState::Running).await;

    // The box now interrupts work, so closing it leaves that work paused.
    desk.io.hud.push(OverlayEvent::BeginEdit);
    until_state(&desk.control, SessionState::Editing).await;
    desk.mouse(true);
    desk.mouse(false);
    desk.io.hud.push(OverlayEvent::CancelEdit);
    desk.paused().await;
    desk.assert_stays_paused().await;

    let desk = Desk::new(1, []).await;
    close_idle_box(&desk).await;
    desk.begin(1).await;
    desk.press("Escape");
    desk.release("Escape");
    desk.paused().await;
    desk.assert_stays_paused().await;
}

#[tokio::test]
async fn closing_the_idle_box_never_lets_a_confirmed_command_restart() {
    for approve in [false, true] {
        let settings = ControlConfig {
            auto_resume_secs: 1,
            execution_mode: ExecutionMode::StepConfirm,
            ..config()
        };
        let desk = Desk::with(settings, [click()]).await;
        close_idle_box(&desk).await;
        desk.control.command(FIRST.into()).await.unwrap();
        until_state(&desk.control, SessionState::Reviewing).await;
        if approve {
            desk.io.confirm(desk.io.last_review().review_id);
            desk.chat.nth(2).await;
        }
        let applied = desk.io.applied.lock().unwrap().len();
        assert_eq!(applied > 0, approve);
        desk.mouse(true);
        desk.mouse(false);
        desk.paused().await;
        desk.assert_stays_paused().await;
        assert_eq!(desk.io.applied.lock().unwrap().len(), applied);
    }
}

fn enter() -> Value {
    tool("key", json!({"chord": ["Enter"]}))
}

/// The Brain asks for Enter and its card is open.
async fn enter_card() -> Desk {
    let desk = Desk::new(1, [enter()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    desk
}

impl Desk {
    fn applied(&self) -> usize {
        self.io.applied.lock().unwrap().len()
    }

    /// Approve the open card after the screen behind it changed.
    async fn approve_after_a_change(&self) -> (u64, u64) {
        let card = self.io.last_review();
        self.io.pixel.fetch_add(60, Ordering::Relaxed);
        self.io.confirm(card.review_id);
        (card.review_id, card.presentation_id)
    }

    async fn next_card(&self, old: (u64, u64)) -> ReviewPrompt {
        until(|| self.io.last_review().presentation_id != old.1).await;
        until_state(&self.control, SessionState::Reviewing).await;
        self.io.last_review()
    }
}

#[tokio::test]
async fn a_changed_screen_asks_again_and_the_old_approval_is_spent() {
    let desk = enter_card().await;
    let old = desk.approve_after_a_change().await;
    let card = desk.next_card(old).await;
    assert_ne!(card.review_id, old.0);
    assert!(card.details.again);
    assert_eq!((desk.applied(), desk.chat.count()), (0, 1));

    // Neither a late click nor the old numbers can approve the new card.
    for (review_id, presentation_id) in
        [old, (card.review_id, old.1), (old.0, card.presentation_id)]
    {
        desk.io
            .hud
            .push(OverlayEvent::ConfirmClicked(ReviewActivation {
                review_id,
                presentation_id,
                verified_origin: true,
            }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    until_state(&desk.control, SessionState::Reviewing).await;
    assert_eq!(desk.applied(), 0);

    desk.io.confirm(card.review_id);
    let told = desk.chat.nth(2).await;
    assert_eq!(desk.applied(), 1);
    assert_paired(&told);
    assert!(!text(&told).contains("Not done"));
}

#[tokio::test]
async fn a_screen_that_keeps_changing_returns_the_step_to_the_model() {
    let desk = enter_card().await;
    for _ in 0..2 {
        let old = desk.approve_after_a_change().await;
        assert!(desk.next_card(old).await.details.again);
    }
    desk.approve_after_a_change().await;
    let told = desk.chat.nth(2).await;
    assert_paired(&told);
    assert!(text(&told).contains("Not done") && has_image(&told));
    let status = desk.control.status().await.unwrap();
    assert_eq!(
        (status.state, status.pause_cause),
        (SessionState::Running, None)
    );
    assert_eq!(desk.applied(), 0);
}

#[tokio::test]
async fn another_window_returns_the_step_to_the_model_without_a_new_card() {
    let desk = enter_card().await;
    let card = desk.io.last_review();
    desk.io.window.store(9, Ordering::Relaxed);
    desk.io.confirm(card.review_id);
    assert!(text(&desk.chat.nth(2).await).contains("Not done"));
    assert_eq!(desk.io.last_review().presentation_id, card.presentation_id);
    assert_eq!(
        desk.control.status().await.unwrap().state,
        SessionState::Running
    );
    assert_eq!(desk.applied(), 0);
}

// The pointer is still on its way from Confirm while the new card is drawn.
#[tokio::test]
async fn motion_does_not_pause_while_the_new_card_is_prepared() {
    let desk = enter_card().await;
    let old = desk.approve_after_a_change().await;
    let card = async {
        desk.next_card(old).await;
    };
    let moving = async {
        loop {
            desk.nudge();
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(desk.control.status().await.unwrap().pause_cause, None);
        }
    };
    tokio::select! {
        () = card => {}
        () = moving => {}
    }
    assert_eq!(desk.applied(), 0);
}

#[tokio::test]
async fn a_target_lost_at_the_last_check_returns_the_step_to_the_model() {
    let desk = enter_card().await;
    let lost = flydive::desktop::CheckResult::Changed;
    desk.io.preflight.lock().unwrap().push_back(lost);
    desk.io.confirm(desk.io.last_review().review_id);
    assert!(text(&desk.chat.nth(2).await).contains("Not done"));
    let status = desk.control.status().await.unwrap();
    assert_eq!(
        (status.state, status.pause_cause),
        (SessionState::Running, None)
    );
    assert_eq!(desk.applied(), 0);
}

const STARTED: &str = "The current objective was already started";

impl Desk {
    /// Press Resume and return the request that carries the task on.
    async fn carry_on(&self) -> String {
        let sent = self.chat.count();
        assert_eq!(
            *self.io.notice.lock().unwrap(),
            Some(MsgKey::PauseResumable)
        );
        self.io.hud.push(OverlayEvent::ResumeClicked);
        let request = text(&self.chat.nth(sent + 1).await);
        assert!(request.contains(FIRST) && request.contains(STARTED));
        request
    }

    async fn assert_nothing_to_carry_on(&self) {
        let sent = self.chat.count();
        assert_ne!(
            *self.io.notice.lock().unwrap(),
            Some(MsgKey::PauseResumable)
        );
        let _ = self.control.resume_request().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(self.chat.count(), sent);
    }
}

#[tokio::test]
async fn resume_carries_on_a_request_that_stopped_at_a_card() {
    let desk = enter_card().await;
    let old = desk.io.last_review();
    desk.press("a");
    desk.release("a");
    desk.paused().await;
    desk.assert_stays_paused().await;
    desk.chat.reply(enter());
    let request = desk.carry_on().await;
    assert!(request.contains("Actions carried out so far: []"));
    // The step needs a card of its own.
    let card = desk.next_card((old.review_id, old.presentation_id)).await;
    assert!(!card.details.again);
    assert_eq!(desk.applied(), 0);
}

#[tokio::test]
async fn the_pause_button_keeps_the_request_for_resume_only() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.control.pause().await.unwrap();
    desk.assert_stays_paused().await;
    desk.carry_on().await;
}

#[tokio::test]
async fn resume_after_the_command_box_carries_on() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.io.hud.push(OverlayEvent::BeginEdit);
    until_state(&desk.control, SessionState::Editing).await;
    desk.io.hud.push(OverlayEvent::CancelEdit);
    desk.paused().await;
    desk.carry_on().await;
}

#[tokio::test]
async fn escape_cancel_stop_and_a_new_command_leave_nothing_to_resume() {
    for paused_first in [false, true] {
        let desk = Desk::new(0, []).await;
        desk.begin(1).await;
        if paused_first {
            desk.nudge();
            desk.paused().await;
        }
        desk.press("Escape");
        desk.paused().await;
        until(|| *desk.io.notice.lock().unwrap() != Some(MsgKey::PauseResumable)).await;
        desk.assert_nothing_to_carry_on().await;
    }

    let desk = enter_card().await;
    desk.control
        .cancel_review(desk.io.last_review().review_id)
        .await
        .unwrap();
    desk.assert_nothing_to_carry_on().await;

    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.control.stop().await.unwrap();
    desk.assert_nothing_to_carry_on().await;

    // The new command is the one that Resume carries on from now on.
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.io.hud.push(OverlayEvent::BeginEdit);
    until_state(&desk.control, SessionState::Editing).await;
    desk.io.hud.push(OverlayEvent::SubmitCommand(SECOND.into()));
    desk.chat.nth(2).await;
    desk.control.pause().await.unwrap();
    desk.io.hud.push(OverlayEvent::ResumeClicked);
    let third = text(&desk.chat.nth(3).await);
    assert!(third.contains(STARTED), "{third}");
    // It was a change to the first request, so the Brain still sees both.
    assert!(third.contains(SECOND) && third.contains(HINT) && third.contains(FIRST));
}

#[tokio::test]
async fn resume_during_the_automatic_wait_starts_one_turn() {
    let desk = Desk::new(1, []).await;
    desk.begin(1).await;
    desk.nudge();
    desk.paused().await;
    desk.control.resume_request().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_400)).await;
    assert_eq!(desk.chat.count(), 2);
}

#[tokio::test]
async fn resume_never_restarts_a_command_line_request() {
    let desk = Desk::new(0, []).await;
    let control = desk.control.clone();
    let command = tokio::spawn(async move {
        control
            .command_with_origin(CommandOrigin::Cli, FIRST.into())
            .await
    });
    desk.chat.nth(1).await;
    desk.nudge();
    desk.paused().await;
    assert_eq!(command.await.unwrap().unwrap(), CommandOutcome::Cancelled);
    desk.assert_nothing_to_carry_on().await;
}

#[tokio::test]
async fn an_approved_action_needs_a_new_card_in_the_resumed_turn() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        execution_mode: ExecutionMode::StepConfirm,
        ..config()
    };
    let desk = Desk::with(settings, [click()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    let first = desk.io.last_review();
    desk.io.confirm(first.review_id);
    desk.chat.nth(2).await;
    let applied = desk.applied();
    assert!(applied > 0);
    desk.nudge();
    desk.paused().await;

    // Standard mode asks about neither click. Only the approved one is special.
    desk.control
        .set_execution_mode(ExecutionMode::Standard)
        .await
        .unwrap();
    desk.chat.reply(tool("click", json!({"target":"Open"})));
    let request = desk.carry_on().await;
    assert!(request.contains(r#"so far: [\"click\"]"#), "{request}");
    desk.chat.reply(click());
    desk.chat.nth(4).await;
    assert!(desk.applied() > applied);
    let applied = desk.applied();
    let card = desk
        .next_card((first.review_id, first.presentation_id))
        .await;
    assert_eq!(desk.applied(), applied);
    desk.io.confirm(card.review_id);
    desk.chat.nth(5).await;

    // An approval in either part keeps the automatic restart off.
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;
    let request = desk.carry_on().await;
    assert!(
        request.contains(r#"so far: [\"click\",\"click\",\"click\"]"#),
        "{request}"
    );
    desk.nudge();
    desk.paused().await;
    desk.assert_stays_paused().await;
}

#[tokio::test]
async fn an_approved_step_cut_off_while_it_was_sent_is_reported_as_unknown() {
    let desk = enter_card().await;
    let sending = desk.io.actuator.lock().await;
    desk.io.confirm(desk.io.last_review().review_id);
    until_state(&desk.control, SessionState::Running).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    desk.nudge();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(sending);
    desk.paused().await;
    let request = desk.carry_on().await;
    assert!(request.contains("outcome is unknown"), "{request}");
}

#[tokio::test]
async fn an_unanswered_card_is_no_approval_and_keeps_the_request() {
    let settings = ControlConfig {
        auto_resume_secs: 1,
        review_timeout: Duration::from_millis(200),
        max_task: Duration::from_millis(600),
        ..config()
    };
    for by_card in [false, true] {
        let desk = Desk::with(settings.clone(), [enter()]).await;
        desk.control.command(FIRST.into()).await.unwrap();
        until_state(&desk.control, SessionState::Reviewing).await;
        let card = desk.io.last_review();
        if by_card {
            // The card closes itself a moment before the timer here.
            tokio::time::sleep(Duration::from_millis(300)).await;
            desk.io
                .hud
                .push(OverlayEvent::CancelClicked(card.review_id));
        }
        desk.paused().await;
        assert_eq!(
            desk.control.status().await.unwrap().pause_cause,
            Some(PauseCause::Review(ReviewRejection::Expired))
        );
        desk.io.confirm(card.review_id);
        desk.assert_stays_paused().await;
        assert_eq!(desk.applied(), 0);

        // Going on needs the user, and the step needs a new card.
        desk.chat.reply(enter());
        let request = desk.carry_on().await;
        assert!(request.contains("nobody answered"), "{request}");
        desk.next_card((card.review_id, card.presentation_id)).await;
        assert_eq!(desk.applied(), 0);
    }
}

#[tokio::test]
async fn a_card_waits_longer_than_a_step_may_take() {
    let settings = ControlConfig {
        review_timeout: Duration::from_millis(200),
        model_timeout: Duration::from_millis(500),
        ..config()
    };
    let desk = Desk::with(settings, [enter()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let status = desk.control.status().await.unwrap();
    assert_eq!(status.state, SessionState::Reviewing);
    assert_eq!((desk.applied(), desk.chat.count()), (0, 1));

    desk.io.confirm(desk.io.last_review().review_id);
    desk.chat.nth(2).await;
    assert_eq!(desk.applied(), 1);
    // The step after it still has a limit.
    desk.paused().await;
}

#[tokio::test]
async fn a_card_for_a_command_line_request_still_closes_soon() {
    let settings = ControlConfig {
        review_timeout: Duration::from_millis(300),
        ..config()
    };
    let desk = Desk::with(settings, [enter()]).await;
    let outcome = desk
        .control
        .command_with_origin(CommandOrigin::Cli, FIRST.into());
    assert!(timeout(Duration::from_secs(4), outcome).await.is_ok());
    assert_eq!(desk.applied(), 0);
    desk.assert_nothing_to_carry_on().await;
}

#[tokio::test]
async fn a_long_request_outlives_the_time_of_one_step() {
    // Each wait ends well within a step. Together they take several.
    let waits = || vec![tool("wait", json!({"ms":300})); 6];
    let step = Duration::from_millis(900);
    let settings = ControlConfig {
        model_timeout: step,
        ..config()
    };
    let desk = Desk::with(settings.clone(), waits()).await;
    let started = std::time::Instant::now();
    desk.begin(7).await;
    assert!(started.elapsed() > step);
    // The Brain now says nothing, so its step runs out.
    desk.paused().await;
    assert!(desk.carry_on().await.contains("because it ran out of time"));

    // Working on does not get past the limit for the whole request.
    let settings = ControlConfig {
        max_task: step,
        ..settings
    };
    let desk = Desk::with(settings, waits()).await;
    desk.control.command(FIRST.into()).await.unwrap();
    desk.paused().await;
    assert!(desk.chat.count() < 7);
    assert!(desk.carry_on().await.contains("because it ran out of time"));
}

#[tokio::test]
async fn a_stuck_brain_is_told_and_may_try_another_way_twice() {
    const ADVICE: &str = "reach the goal another way";
    let desk = Desk::new(0, no_effect(2)).await;
    desk.begin(3).await;
    let state = desk.control.status().await.unwrap().state;
    assert_eq!(state, SessionState::Running);
    assert!(!text(&desk.chat.nth(2).await).contains(ADVICE));
    assert!(text(&desk.chat.nth(3).await).contains(ADVICE));

    let desk = Desk::new(0, no_effect(20)).await;
    desk.control.command(FIRST.into()).await.unwrap();
    desk.paused().await;
    let cause = desk.control.status().await.unwrap().pause_cause;
    assert_eq!((cause, desk.applied()), (Some(PauseCause::NoProgress), 6));
}

#[tokio::test]
async fn two_unverified_actions_trigger_reevaluation_and_skip_queued_tail() {
    const ADVICE: &str = "reach the goal another way";
    let p = |x: f64, y: f64| tool("click", json!({"target":{"point":{"x":x,"y":y}}}));
    let desk = Desk::new(0, [p(0.2, 0.2), p(0.3, 0.3)]).await;
    *desk.io.verdict.lock().unwrap() = Some(flydive::models::Verdict::Uncertain {
        reason: "No visible change at the target or elsewhere".into(),
    });
    // Advance a pixel before each click so ProgressGuard sees change, isolating VerifyBudget.
    desk.control.command(FIRST.into()).await.unwrap();
    desk.chat.nth(1).await;
    desk.io.pixel.fetch_add(40, Ordering::Relaxed);
    desk.chat.nth(2).await;
    assert!(!text(&desk.chat.nth(2).await).contains(ADVICE));
    desk.io.pixel.fetch_add(40, Ordering::Relaxed);
    let third = text(&desk.chat.nth(3).await);
    assert!(third.contains(ADVICE), "{third}");

    // Queued non-coordinate updates in a live dialogue are skipped once two actions stall.
    let io = Arc::new(Harness::default());
    let c = io.start().await;
    c.command(FIRST.into()).await.unwrap();
    until(|| !io.brains.lock().unwrap().is_empty()).await;
    let brain = io.brains.lock().unwrap()[0].1.clone();
    let status = c.status().await.unwrap();
    for (i, key) in ["Right", "Left", "Up"].into_iter().enumerate() {
        brain
            .unbounded_send(BrainEvent::Update {
                envelope: Envelope {
                    session_id: status.session_id.clone(),
                    generation_id: status.generation_id,
                    seq: (i + 1) as u64,
                    command_id: format!("k{i}"),
                    observation_id: None,
                    scene_revision: status.scene_revision,
                },
                update: Update::Ready(Action::Key {
                    chord: vec![key.into()],
                }),
            })
            .unwrap();
    }
    until(|| {
        io.brain_inputs
            .lock()
            .unwrap()
            .iter()
            .filter(|i| matches!(i, flydive::models::BrainInput::ToolResult { .. }))
            .count()
            >= 3
    })
    .await;
    assert_eq!(io.applied.lock().unwrap().len(), 2);
    let skipped = io.brain_inputs.lock().unwrap().iter().any(|input| {
        matches!(
            input,
            flydive::models::BrainInput::ToolResult {
                command_id,
                result: ResultMsg::Nack { reason, .. }
            } if command_id == "k2" && reason.contains("Not run")
        )
    });
    assert!(skipped, "3rd queued key should be skipped after 2 stalled actions");
}

fn task_list() -> Value {
    tool(
        "task_list",
        json!({"tasks":[{"task":"find the figures","done":true},{"task":"send the summary","done":false}],
            "notes":"total is 41"}),
    )
}

#[tokio::test]
async fn the_task_list_stays_with_its_request() {
    let desk = Desk::new(1, [task_list(), tool("wait", json!({"ms":1}))]).await;
    desk.begin(3).await;
    let has_list = |sent: &str| {
        [r#"Still to do: [\"send the summary\"]"#, "total is 41"]
            .iter()
            .all(|part| sent.contains(part))
    };
    assert!(!text(&desk.chat.nth(1).await).contains("Still to do"));
    let sent = text(&desk.chat.nth(2).await);
    assert!(has_list(&sent), "{sent}");
    assert_eq!(desk.applied(), 0);

    // It survives a pause, but not the end of the request.
    desk.control.pause().await.unwrap();
    desk.paused().await;
    assert!(has_list(&desk.carry_on().await));
    desk.chat.reply(done());
    desk.next(SECOND).await;
    until_state(&desk.control, SessionState::Ready).await;
    assert!(!text(&desk.next("something else").await).contains("Still to do"));

    // Nor does it outlive a request that the user gave up.
    let desk = Desk::new(1, [task_list()]).await;
    desk.begin(2).await;
    desk.press("Escape");
    desk.paused().await;
    desk.control.resume().await.unwrap();
    assert!(!text(&desk.next(SECOND).await).contains("Still to do"));
}

/// The server sends these bytes and closes the connection.
fn fault(bytes: String) -> Value {
    json!({"fault": bytes})
}

fn unavailable() -> Value {
    fault(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
    )
}

/// A whole click arrives, but the reply around it never ends.
fn cut_off() -> Value {
    fault(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 99999\r\n\r\ndata: {}\n\n",
        json!({"choices":[{"delta":click()["choices"][0]["delta"]}]})
    ))
}

#[tokio::test]
async fn a_lost_connection_is_tried_again_without_repeating_an_action() {
    let once = Desk::new(0, [click()]).await;
    once.begin(2).await;
    let one_click = once.applied();
    assert!(one_click > 0);

    for faults in [vec![unavailable(), cut_off()], vec![fault(String::new())]] {
        let broken = faults.len();
        let desk = Desk::new(0, std::iter::once(click()).chain(faults)).await;
        desk.begin(2 + broken).await;
        assert_eq!(desk.applied(), one_click);
        let requests = desk.chat.requests.lock().unwrap().clone();
        for again in &requests[2..] {
            assert_eq!(again["messages"], requests[1]["messages"]);
        }
        let state = desk.control.status().await.unwrap().state;
        assert_eq!(state, SessionState::Running);
    }
}

#[tokio::test]
async fn a_lost_connection_is_reported_at_once_on_the_first_step_and_escape_ends_the_wait() {
    let desk = Desk::new(0, [unavailable()]).await;
    desk.control.command(FIRST.into()).await.unwrap();
    desk.paused().await;
    assert_eq!(desk.chat.count(), 1);

    let desk = Desk::new(0, [click(), unavailable()]).await;
    desk.begin(2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    desk.press("Escape");
    desk.paused().await;
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    assert_eq!(desk.chat.count(), 2);
}

#[tokio::test]
async fn a_very_long_request_drops_its_oldest_steps_but_not_the_request() {
    let big = || {
        let task = json!({"task":"x".repeat(200),"done":false});
        tool("task_list", json!({"tasks": vec![task; 40]}))
    };
    let desk = Desk::new(0, (0..40).map(|_| big())).await;
    desk.begin(41).await;
    let requests = desk.chat.requests.lock().unwrap().clone();
    for request in &requests {
        assert_paired(request);
        let sent = text(request);
        assert!(
            sent.contains(FIRST) && sent.len() < 400_000,
            "{}",
            sent.len()
        );
    }
    assert!(!text(&requests[5]).contains("no longer in this conversation"));
    assert!(text(&requests[40]).contains("no longer in this conversation"));
}

#[tokio::test]
async fn an_approved_enter_is_never_sent_twice_after_resume() {
    // The model writes the same Enter in another case.
    let desk = enter_card().await;
    let old = desk.io.last_review();
    desk.io.confirm(old.review_id);
    desk.chat.nth(2).await;
    assert_eq!(desk.applied(), 1);
    desk.nudge();
    desk.paused().await;
    desk.chat.reply(tool("key", json!({"chord": ["enter"]})));
    desk.carry_on().await;
    desk.next_card((old.review_id, old.presentation_id)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(desk.applied(), 1);
}

impl Desk {
    fn prompt(&self, open: bool) {
        self.io.prompt.store(open, Ordering::Relaxed);
    }

    async fn waits_for_prompt(&self) {
        until(|| *self.io.notice.lock().unwrap() == Some(MsgKey::PauseSystemPrompt)).await;
        let status = self.control.status().await.unwrap();
        assert_eq!(
            (status.state, status.pause_cause, status.error_pause),
            (SessionState::Paused, Some(PauseCause::SystemPrompt), false)
        );
    }

    /// The wait after a prompt is longer than the one other tests use.
    async fn after_prompt(&self, requests: usize) -> String {
        timeout(Duration::from_secs(8), async {
            while self.chat.count() < requests {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the request did not continue");
        text(&self.chat.nth(requests).await)
    }
}

#[tokio::test]
async fn an_administrator_prompt_holds_the_request_until_the_user_answers() {
    let desk = Desk::new(0, [click()]).await;
    desk.begin(2).await;
    desk.prompt(true);
    desk.waits_for_prompt().await;
    // Typing the password takes longer than the quiet time after the prompt.
    tokio::time::sleep(Duration::from_millis(2_600)).await;
    assert_eq!(desk.chat.count(), 2);
    desk.waits_for_prompt().await;
    let applied = desk.applied();

    desk.prompt(false);
    let request = desk.after_prompt(3).await;
    assert!(request.contains(FIRST) && request.contains(STARTED));
    assert!(request.contains(r#"carried out so far: [\"click\"]"#));
    assert!(request.contains("system prompt"));
    assert!(request.contains("the user declined it. Do not start it again."));
    until_state(&desk.control, SessionState::Running).await;
    assert_eq!(desk.applied(), applied);
}

#[tokio::test]
async fn a_screenshot_that_fails_behind_a_prompt_is_not_an_error() {
    let desk = Desk::new(0, []).await;
    desk.prompt(true);
    let _ = desk.control.command(FIRST.into()).await;
    desk.waits_for_prompt().await;
    assert_eq!(desk.chat.count(), 0);
    desk.prompt(false);
    assert!(desk.after_prompt(1).await.contains(FIRST));
}

#[tokio::test]
async fn using_the_computer_after_a_prompt_only_delays_the_request() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.prompt(true);
    desk.waits_for_prompt().await;
    desk.prompt(false);
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        desk.nudge();
    }
    assert_eq!(desk.chat.count(), 1);
    desk.after_prompt(2).await;
}

#[tokio::test]
async fn escape_during_a_prompt_drops_the_request() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    desk.prompt(true);
    desk.waits_for_prompt().await;
    desk.press("Escape");
    until(|| *desk.io.notice.lock().unwrap() != Some(MsgKey::PauseSystemPrompt)).await;
    desk.prompt(false);
    tokio::time::sleep(Duration::from_millis(2_600)).await;
    desk.assert_nothing_to_carry_on().await;
}

#[tokio::test]
async fn a_prompt_after_an_approved_step_continues_and_asks_again() {
    let desk = enter_card().await;
    let old = desk.io.last_review();
    desk.prompt(true);
    desk.io.confirm(old.review_id);
    desk.waits_for_prompt().await;
    assert_eq!(desk.applied(), 0);
    desk.chat.reply(enter());
    desk.prompt(false);
    desk.after_prompt(2).await;
    // The spent approval covers nothing in the new turn.
    desk.next_card((old.review_id, old.presentation_id)).await;
    assert_eq!(desk.applied(), 0);
}

#[tokio::test]
async fn prompts_in_a_row_without_an_action_wait_for_the_user() {
    let desk = Desk::new(0, []).await;
    desk.begin(1).await;
    for requests in 2..=4 {
        desk.prompt(true);
        desk.waits_for_prompt().await;
        desk.prompt(false);
        desk.after_prompt(requests).await;
    }
    desk.prompt(true);
    desk.paused().await;
    desk.prompt(false);
    tokio::time::sleep(Duration::from_millis(2_600)).await;
    assert_eq!(desk.chat.count(), 4);
    desk.carry_on().await;
}

#[tokio::test]
async fn a_command_line_request_is_not_repeated_after_a_prompt() {
    let desk = Desk::new(0, []).await;
    desk.prompt(true);
    let control = desk.control.clone();
    let result = control
        .command_with_origin(CommandOrigin::Cli, FIRST.into())
        .await;
    assert_eq!(result.unwrap(), CommandOutcome::Cancelled);
    desk.waits_for_prompt().await;
    desk.prompt(false);
    until_state(&desk.control, SessionState::Ready).await;
    assert_eq!(desk.chat.count(), 0);
}

#[tokio::test]
async fn a_window_that_runs_as_administrator_is_reported_and_never_touched() {
    let point = || tool("click", json!({"target":"0.5,0.5"}));
    for (action, reply) in [("click", click()), ("point", point()), ("enter", enter())] {
        let desk = Desk::new(0, [reply]).await;
        desk.io.elevated.store(true, Ordering::Relaxed);
        desk.begin(2).await;
        let request = text(&desk.chat.nth(2).await);
        assert!(
            request.contains("runs as administrator"),
            "{action}: {request}"
        );
        assert_eq!(desk.applied(), 0, "{action}");
        let status = desk.control.status().await.unwrap();
        assert_eq!(
            (status.state, status.pause_cause),
            (SessionState::Running, None),
            "{action}"
        );
    }
}

#[tokio::test]
async fn a_drag_that_ends_on_an_administrator_window_never_starts() {
    let drag = || {
        tool(
            "drag",
            json!({"from":{"point":{"x":0.2,"y":0.5}},"to":{"point":{"x":0.9,"y":0.5}}}),
        )
    };
    for (edge, applied) in [(None, 1), (Some(320), 0)] {
        let desk = Desk::new(0, [drag()]).await;
        *desk.io.elevated_right_of.lock().unwrap() = edge;
        desk.begin(2).await;
        let request = text(&desk.chat.nth(2).await);
        assert_eq!(
            request.contains("runs as administrator"),
            edge.is_some(),
            "{request}"
        );
        assert_eq!(desk.applied(), applied, "{edge:?}");
    }
}

#[tokio::test]
async fn clip_resume_rejects_a_different_row_near_the_previous_click() {
    let point = |x:f64, y:f64| tool("click", json!({"target":{"point":{"x":x,"y":y}}}));
    let desk = Desk::new(0, [point(0.12976,0.9240)]).await;
    *desk.io.front.lock().unwrap() = Some("explorer.exe".into());
    *desk.io.label.lock().unwrap() = Some("New folder (2)".into());
    desk.begin(2).await;
    let applied = desk.applied();
    assert!(applied > 0);
    desk.control.pause().await.unwrap();
    desk.paused().await;
    *desk.io.label.lock().unwrap() = Some("hiberfil.sys".into());
    desk.chat.reply(point(0.12819,0.92586));
    desk.carry_on().await;
    let result = desk.chat.nth(4).await;
    assert_eq!(desk.applied(), applied);
    assert!(text(&result).contains("stale_target"));
    assert_paired(&result);
}

#[tokio::test]
async fn explorer_drift_returns_enter_to_planner_instead_of_chasing_the_user() {
    let desk = Desk::new(0, [enter()]).await;
    *desk.io.front.lock().unwrap() = Some("explorer.exe".into());
    desk.control.command(FIRST.into()).await.unwrap();
    until_state(&desk.control, SessionState::Reviewing).await;
    desk.approve_after_a_change().await;
    let response = desk.chat.nth(2).await;
    assert_eq!(desk.applied(),0);
    assert!(has_image(&response));
    assert!(text(&response).contains("Not done"));
    assert_eq!(desk.control.status().await.unwrap().review_id, None);
}

#[tokio::test]
async fn resume_rejects_shifted_row_across_prior_clicks_and_warns_planner() {
    let point = |x: f64, y: f64| tool("click", json!({"target":{"point":{"x":x,"y":y}}}));
    let desk = Desk::new(0, [point(0.12976, 0.9240), point(0.50, 0.10)]).await;
    *desk.io.front.lock().unwrap() = Some("explorer.exe".into());
    *desk.io.label.lock().unwrap() = Some("New folder (2)".into());
    desk.begin(2).await;
    *desk.io.label.lock().unwrap() = Some("Home".into());
    desk.chat.nth(3).await;
    let applied = desk.applied();
    assert_eq!(applied, 2);
    desk.control.pause().await.unwrap();
    desk.paused().await;
    *desk.io.label.lock().unwrap() = Some("hiberfil.sys".into());
    desk.chat.reply(point(0.158, 0.926));
    let resumed = desk.carry_on().await;
    assert!(
        resumed.contains("do not reuse") || resumed.contains("never reuse"),
        "{resumed}"
    );
    let result = desk.chat.nth(5).await;
    assert_eq!(desk.applied(), applied);
    assert!(text(&result).contains("stale_target"), "{result}");
    assert_paired(&result);
}
