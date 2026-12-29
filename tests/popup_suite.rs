//! Controller + Direct motor on a synthetic desktop. The HTTP fixture checks
//! the actual JPEG delivered to the model without sending desktop input.
#[allow(dead_code)]
#[path = "models_motor_fixtures.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "fixtures/surface/semantic.rs"]
mod semantic;
#[allow(dead_code)]
#[path = "control_support.rs"]
mod support;
use base64::{Engine, engine::general_purpose::STANDARD};
use flydive::{
    control::*,
    desktop::{
        CaptureRequest, DesktopBackend, FakeDesktop, InputKind, MonitorInfo, MouseButton,
        NormPoint, Observation, Primitive, Rect, WindowInfo,
    },
    models::{Check, LocalDecider, ModelBundle, Target, Verdict, brain, motor, verify},
};
use futures::StreamExt;
use image::{Rgba, RgbaImage};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::{Harness, config, envelope};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
async fn start(d: Arc<dyn DesktopBackend>, io: &Arc<Harness>) -> ControlHandle {
    let mut cfg = config();
    cfg.execution_mode = ExecutionMode::Standard;
    cfg.action_block_enabled = true;
    start_control(
        cfg,
        d,
        io.clone(),
        None,
        ModelBundle {
            speech: io.clone(),
            brain: io.clone(),
            capabilities: io.capabilities,
            decider: Arc::new(LocalDecider::default()),
            motor: motor::build(&fixture::profile("direct", None), None).unwrap(),
            verify: verify::build(&fixture::profile("os", None), None).unwrap(),
        },
    )
    .await
    .unwrap()
}
fn click(count: u8) -> Update {
    Update::Ready(Action::Click {
        target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
        button: MouseButton::Left,
        count,
    })
}
fn screen() -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
    }
}
fn win(id: &str) -> WindowInfo {
    WindowInfo {
        id: id.into(),
        title: "Page".into(),
        app: Some("Browser".into()),
        editable: None,
        bounds: Some(screen()),
    }
}
fn picture(popup: bool) -> RgbaImage {
    let mut f = RgbaImage::from_pixel(1280, 720, Rgba([235, 235, 235, 255]));
    for y in 0..36 {
        for x in 0..1280 {
            f.put_pixel(x, y, Rgba([40, 40, 40, 255]));
        }
    }
    if popup {
        for y in 250..470 {
            for x in 410..870 {
                f.put_pixel(x, y, Rgba([30, 50, 180, 255]));
            }
        }
    }
    f
}
async fn prepare() -> (Arc<FakeDesktop>, ControlHandle) {
    let d = Arc::new(FakeDesktop::new());
    d.set_frame(picture(false)).unwrap();
    d.set_active_window(Some(win("A")));
    let io = Arc::new(Harness::default());
    let c = start(d.clone(), &io).await;
    let f = c.observe(CaptureRequest::default()).await.unwrap();
    assert_eq!(f.active_window.unwrap().id, "A");
    (d, c)
}
#[tokio::test]
async fn a_stale_point_is_refused_without_blocking_an_unchanged_target() {
    for case in ["unchanged", "same-window", "new-window", "distant-change"] {
        let (d, c) = prepare().await;
        let env = envelope(&c.status().await.unwrap());
        match case {
            "same-window" => d.set_frame(picture(true)).unwrap(),
            "new-window" => d.set_active_window(Some(win("B"))),
            "distant-change" => {
                let mut other = picture(false);
                for y in 50..120 {
                    for x in 10..150 {
                        other.put_pixel(x, y, Rgba([20, 20, 20, 255]));
                    }
                }
                d.set_frame(other).unwrap();
            }
            _ => {}
        }
        let result = timeout(Duration::from_secs(5), c.submit(env, click(1)))
            .await
            .unwrap();
        let allowed = matches!(case, "unchanged" | "distant-change");
        assert_eq!(
            d.recorded().len(),
            usize::from(allowed),
            "{case}: {result:?}"
        );
        if !allowed {
            assert!(
                !matches!(result, Ok(ResultMsg::Verified(_))),
                "{case}: {result:?}"
            );
        }
        assert!(d.held_buttons().is_empty());
        let _ = c.stop().await;
    }
}

#[tokio::test]
async fn popup_guard_checks_the_actual_target_not_a_nearby_icon() {
    for (left, width, covered) in [(628, 24, true), (668, 24, false), (515, 250, true)] {
        let (desktop, control) = prepare().await;
        let mut frame = picture(false);
        // Neither a floating control nor a thin dropdown row needs a new
        // window. Both can cover the point without changing keyboard focus.
        for y in 351..369 {
            for x in left..left + width {
                frame.put_pixel(x, y, Rgba([160, 165, 170, 255]));
            }
        }
        desktop.set_frame(frame).unwrap();
        let env = envelope(&control.status().await.unwrap());
        let result = timeout(Duration::from_secs(5), control.submit(env, click(1)))
            .await
            .unwrap();
        assert_eq!(
            desktop.recorded().len(),
            usize::from(!covered),
            "{left} {result:?}"
        );
        if covered {
            assert!(matches!(result, Ok(ResultMsg::Failed(reason)) if reason == "stale_target"));
        }
        assert!(desktop.held_buttons().is_empty());
        let _ = control.stop().await;
    }
}

#[tokio::test]
async fn an_unchanged_accessibility_node_cannot_be_clicked_through_a_popup() {
    use flydive::host::{ExternalHost, ExternalReply, ExternalRequest, LocalHost};

    for case in ["same", "covered", "delete", "confirm"] {
        let io = Arc::new(Harness::default());
        let control = io.start().await;
        let provider = Arc::new(semantic::Provider::default());
        provider.snapshot_mode.store(2, Ordering::SeqCst);
        let host = LocalHost::new(control.clone()).with_semantic_provider(provider);
        let ExternalReply::Registered(caps) =
            host.request(ExternalRequest::RegisterClient).await.unwrap()
        else {
            panic!("registration")
        };
        let before = control.observe(CaptureRequest::default()).await.unwrap();
        let ExternalReply::Semantic(tree) = host
            .request(ExternalRequest::Observe {
                client: caps.client_scope,
                include_image: false,
                monitor_id: None,
                roi: None,
                max_size: None,
                since_observation_id: None,
            })
            .await
            .unwrap()
        else {
            panic!("semantic view")
        };
        let node = tree.nodes.iter().find(|n| n.role == "button").unwrap();
        let mut next = before.clone();
        // Even when the old node and pixels are unchanged, the native hit
        // can now belong to a different, risky control over the same spot.
        *io.label.lock().unwrap() = Some(
            match case {
                "delete" => "Delete",
                "confirm" => "Có",
                _ => "Format",
            }
            .into(),
        );
        if case == "covered" {
            // The same "Format" node still exists at (25,30) on the desktop.
            // Its covered center is near (4,2) in the 64x48 test raster.
            let pixels = Arc::make_mut(&mut next.frame);
            for y in 0..10 {
                for x in 0..16 {
                    pixels.put_pixel(x, y, Rgba([30, 50, 180, 255]));
                }
            }
        }
        io.observations.lock().unwrap().extend([next.clone(), next]);
        let result = control
            .submit(
                envelope(&control.status().await.unwrap()),
                Update::Ready(Action::Click {
                    target: Target::Node(u64::from(node.id)),
                    button: MouseButton::Left,
                    count: 1,
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            io.applied.lock().unwrap().len(),
            usize::from(case == "same"),
            "{case}: {result:?}"
        );
        if case != "same" {
            assert_eq!(result, ResultMsg::Failed("stale_target".into()));
        }
        let _ = control.stop().await;
    }
}

#[tokio::test]
async fn reduced_client_coordinates_are_checked_against_the_live_screen() {
    for popup in [false, true] {
        let (desktop, control) = prepare().await;
        let frame = control
            .observe(CaptureRequest {
                monitor_id: None,
                max_size: Some((854, 480)),
            })
            .await
            .unwrap();
        assert!(frame.frame.width() < frame.bounds.width);
        desktop.set_frame(picture(popup)).unwrap();
        let result = control
            .submit(envelope(&control.status().await.unwrap()), click(1))
            .await;
        assert_eq!(
            desktop.recorded().len(),
            usize::from(!popup),
            "{popup}: {result:?}"
        );
        if popup {
            assert!(matches!(result, Ok(ResultMsg::Failed(reason)) if reason == "stale_target"));
        }
        assert!(desktop.held_buttons().is_empty());
        let _ = control.stop().await;
    }
}

#[tokio::test]
async fn a_menu_opened_by_hover_cannot_retarget_a_queued_click() {
    for popup in [false, true] {
        let (desktop, control) = prepare().await;
        let target = Target::Point(NormPoint { x: 0.5, y: 0.5 });
        let block = ActionBlock::new(vec![
            ActionBlockStep::Move {
                target: target.clone(),
            },
            ActionBlockStep::Click {
                target,
                button: MouseButton::Left,
                count: 1,
            },
        ])
        .unwrap();
        let frame = picture(popup);
        let mut events = desktop.events();
        let handle = control.clone();
        let env = envelope(&control.status().await.unwrap());
        let task = tokio::spawn(async move { handle.submit(env, Update::Block(block)).await });
        timeout(Duration::from_secs(5), async {
            loop {
                let event = events.next().await.unwrap().unwrap();
                if matches!(event.kind, InputKind::Motion { .. }) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        desktop.set_frame(frame).unwrap();
        let result = timeout(Duration::from_secs(6), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let clicks = desktop
            .recorded()
            .iter()
            .filter(|p| matches!(p, Primitive::Click { .. }))
            .count();
        assert_eq!(clicks, usize::from(!popup), "{result:?}");
        if popup {
            assert!(
                matches!(result,ResultMsg::Block(BlockOutcome::Aborted { completed_steps: 1, ref reason, .. }) if reason=="stale_target"),
                "{result:?}"
            );
        }
        assert!(desktop.held_buttons().is_empty());
        let _ = control.stop().await;
    }
}

#[tokio::test]
async fn a_popup_during_pointer_travel_cancels_the_first_press() {
    let (d, c) = prepare().await;
    let modal = picture(true);
    let env = envelope(&c.status().await.unwrap());
    let mut events = DesktopBackend::events(d.as_ref());
    let handle = c.clone();
    let job = tokio::spawn(async move { handle.submit(env, click(1)).await });
    timeout(Duration::from_secs(5), async {
        while let Some(event) = events.next().await {
            if matches!(event.unwrap().kind, InputKind::Motion { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();
    d.set_frame(modal).unwrap();
    let result = timeout(Duration::from_secs(5), job).await.unwrap().unwrap();
    assert!(d.recorded().is_empty(), "{result:?}");
    assert!(d.held_buttons().is_empty());
    while let Ok(Some(e)) = timeout(Duration::from_millis(30), events.next()).await {
        assert!(!matches!(
            e.unwrap().kind,
            InputKind::Button { pressed: true, .. }
        ));
    }
    let _ = c.stop().await;
}

#[tokio::test]
async fn double_click_stops_on_a_popup_but_allows_row_selection() {
    for case in [
        "same-window",
        "new-window",
        "compact",
        "small-overlay",
        "selection",
    ] {
        let (d, c) = prepare().await;
        let mut next = picture(matches!(case, "same-window" | "new-window"));
        if case == "compact" {
            for y in 345..375 {
                for x in 620..660 {
                    next.put_pixel(x, y, Rgba([40, 40, 40, 255]));
                }
            }
        }
        if case == "small-overlay" {
            for y in 351..369 {
                for x in 628..652 {
                    next.put_pixel(x, y, Rgba([160, 165, 170, 255]));
                }
            }
        }
        if case == "selection" {
            for y in 348..372 {
                for x in 320..940 {
                    next.put_pixel(x, y, Rgba([120, 155, 220, 255]));
                }
            }
        }
        let env = envelope(&c.status().await.unwrap());
        let mut events = DesktopBackend::events(d.as_ref());
        let handle = c.clone();
        let job = tokio::spawn(async move { handle.submit(env, click(2)).await });
        let mut downs = 0;
        timeout(Duration::from_secs(5), async {
            while let Some(e) = events.next().await {
                if matches!(e.unwrap().kind, InputKind::Button { pressed: true, .. }) {
                    downs += 1;
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(downs, 1);
        d.set_frame(next).unwrap();
        if case == "new-window" {
            d.set_active_window(Some(win("B")));
        }
        let result = timeout(Duration::from_secs(5), job).await.unwrap().unwrap();
        while let Ok(Some(e)) = timeout(Duration::from_millis(30), events.next()).await {
            if matches!(e.unwrap().kind, InputKind::Button { pressed: true, .. }) {
                downs += 1;
            }
        }
        assert_eq!(
            downs,
            if case == "selection" { 2 } else { 1 },
            "{case}: {result:?}"
        );
        assert!(d.held_buttons().is_empty());
        let _ = c.stop().await;
    }
}

// A popup such as a context menu may have a separate native root while the
// foreground stays on the app. The desktop supplies simulated root identities.
// The controller, policy and TargetBinding::check are the real implementations.
mod nonactivating {
    use super::*;
    use flydive::desktop::{
        Capabilities, CheckResult, DesktopError, InputEvent, Receipt, TargetBinding,
        WindowIdentity, viewport::ResolvedPoint,
    };
    use flydive::surface::SurfaceKind;
    use futures::{future::BoxFuture, stream::BoxStream};
    use std::sync::atomic::AtomicBool;
    use tokio_util::sync::CancellationToken;

    struct Layered {
        io: Arc<Harness>,
        shown: AtomicBool,
        show_after_first_hit: bool,
    }
    impl Layered {
        fn top(&self, foreground: &WindowIdentity) -> WindowIdentity {
            let mut result = foreground.clone();
            if self.shown.load(Ordering::SeqCst) {
                result.id = "B".into();
            }
            result
        }
    }
    impl DesktopBackend for Layered {
        fn observe(
            &self,
            request: CaptureRequest,
        ) -> BoxFuture<'_, Result<Observation, DesktopError>> {
            Box::pin(async move {
                let mut obs = self.io.observe(request).await?;
                obs.active_window.as_mut().unwrap().id = "A".into();
                if self.shown.load(Ordering::SeqCst) {
                    let px = Arc::make_mut(&mut obs.frame);
                    for y in 12..36 {
                        for x in 20..44 {
                            px.put_pixel(x, y, Rgba([30, 50, 180, 255]));
                        }
                    }
                }
                Ok(obs)
            })
        }
        fn hit_window(&self, _: (i32, i32), fg: &WindowIdentity) -> Option<WindowIdentity> {
            let seen = self.top(fg);

            if self.show_after_first_hit {
                self.shown.store(true, Ordering::SeqCst);
            }
            Some(seen)
        }
        fn preflight<'a>(&'a self, t: &'a TargetBinding) -> BoxFuture<'a, CheckResult> {
            let mut live = t.evidence.clone();
            let fg = live.foreground.as_ref().unwrap();
            assert_eq!(fg.id, "A");
            live.hit = Some(self.top(fg));
            let point = t.anchor.map(|anchor| ResolvedPoint {
                anchor,
                region: None,
            });
            Box::pin(std::future::ready(t.check(
                SurfaceKind::Native,
                None,
                &live,
                point.as_ref(),
            )))
        }
        fn apply(
            &self,
            id: u64,
            p: Primitive,
            ct: CancellationToken,
        ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
            self.io.apply(id, p, ct)
        }
        fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
            DesktopBackend::events(self.io.as_ref())
        }
        fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
            self.io.release_all_inputs()
        }
        fn capabilities(&self) -> Capabilities {
            DesktopBackend::capabilities(self.io.as_ref())
        }
    }
    #[tokio::test]
    async fn only_a_preexisting_menu_can_receive_a_click() {
        for when in ["visible-originally", "after-screenshot", "after-first-hit"] {
            let io = Arc::new(Harness::default());
            io.pixel.store(80, Ordering::Relaxed);
            let d = Arc::new(Layered {
                io: io.clone(),
                shown: AtomicBool::new(when == "visible-originally"),
                show_after_first_hit: when == "after-first-hit",
            });
            let c = start(d.clone(), &io).await;
            let frame = c.observe(CaptureRequest::default()).await.unwrap();
            assert_eq!(frame.active_window.as_ref().unwrap().id, "A");
            assert_eq!(
                frame.frame.get_pixel(32, 24).0[0] == 30,
                when == "visible-originally"
            );
            let env = envelope(&c.status().await.unwrap());
            if when == "after-screenshot" {
                d.shown.store(true, Ordering::SeqCst);
            }
            let r = timeout(Duration::from_secs(4), c.submit(env, click(1)))
                .await
                .unwrap();
            let n = io.applied.lock().unwrap().len();

            assert_eq!(n, usize::from(when == "visible-originally"), "{when} {r:?}");
            let _ = c.stop().await;
        }
    }
}

#[tokio::test]
async fn a_button_highlight_alone_cannot_confirm_an_open_menu() {
    let mut before = fixture::observation(1);
    before.bounds = screen();
    before.frame = Arc::new(picture(false));
    before.active_window = Some(win("A"));
    before.monitors.clear();
    let mut after = before.clone();
    after.observation_id = 2;
    let pixels = Arc::make_mut(&mut after.frame);
    for y in 70..88 {
        for x in 70..100 {
            pixels.put_pixel(x, y, Rgba([40, 130, 225, 255]));
        }
    }
    let roi = Rect {
        x: 35,
        y: 40,
        width: 160,
        height: 120,
    };
    let profile = fixture::profile("os", None);
    for verifier in [
        verify::build(&profile, None).unwrap(),
        verify::build_with_roi(&profile, None, roi).unwrap(),
    ] {
        for effect in [
            "Menu opened",
            "Context menu opened",
            "Mở hộp thoại",
            "Show the drop-down",
            "Popup appeared",
        ] {
            let check = Check {
                before: before.clone(),
                after: after.clone(),
                target_roi: Some(roi),
                expected_effect: effect.into(),
                predicate: None,
                stop_condition: None,
            };
            let verdict = verifier.assess(fixture::ctx(), check).await.unwrap();
            assert!(
                matches!(verdict, Verdict::Uncertain { .. }),
                "{effect}: {verdict:?}"
            );
        }
    }
}

async fn get_request(l: &TcpListener) -> (TcpStream, Value) {
    let mut sock = timeout(Duration::from_secs(10), l.accept())
        .await
        .expect("HTTP request")
        .unwrap()
        .0;
    let data = fixture::request(&mut sock).await.body;
    (sock, data)
}
async fn send_tool(mut s: TcpStream, call: Option<(&str, &str, Value)>) {
    let event = match call {
        Some((id, name, args)) => {
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{"name":name,"arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]})
        }
        None => json!({"choices":[{"delta":{"content":"Test complete"},"finish_reason":"stop"}]}),
    };
    let body = format!("data: {event}\n\n");
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(reply.as_bytes()).await.unwrap();
}
fn shows_popup(data: &Value) -> bool {
    let images = data["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|msg| msg["content"].as_array())
        .flatten()
        .filter_map(|part| part["image_url"]["url"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        images.len(),
        1,
        "Only the current screen belongs in a tool response"
    );
    let bytes = STANDARD
        .decode(images[0].strip_prefix("data:image/jpeg;base64,").unwrap())
        .unwrap();
    let im = image::load_from_memory(&bytes).unwrap().into_rgb8();
    assert_eq!(im.dimensions(), (1728, 972));
    // Only the test popup uses this blue. A single-row menu can appear
    // completely outside the original foreground window.
    [(im.width() / 2, im.height() / 2), (1593, 720)]
        .into_iter()
        .any(|(x, y)| {
            let px = im.get_pixel(x, y).0;
            px[2] > 130 && px[0] < 80
        })
}
fn page(popup: bool) -> RgbaImage {
    let mut f = RgbaImage::from_pixel(1920, 1080, Rgba([235, 235, 235, 255]));
    for y in 0..45 {
        for x in 0..1920 {
            f.put_pixel(x, y, Rgba([40, 40, 40, 255]));
        }
    }
    if popup {
        for y in 420..660 {
            for x in 680..1240 {
                f.put_pixel(x, y, Rgba([30, 50, 180, 255]));
            }
        }
    }
    f
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn direct_returns_the_actual_popup_in_the_next_model_screenshot() {
    for case in [
        "same-HWND",
        "new-HWND",
        "late",
        "highlight-then-popup",
        "brief",
        "brief-menu-outside",
        "after-sample",
    ] {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut p = fixture::profile(
            "deepseek-chat",
            Some(format!("http://{}/v1", l.local_addr().unwrap())),
        );
        p.model = Some("deepseek-flash".into());
        let b = brain::build_with_vision(
            &p,
            None,
            brain::MotorMode::Direct,
            brain::Vision {
                vision_max_edge: 1728,
                ..Default::default()
            },
        )
        .unwrap();
        let rect = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let d = Arc::new(
            FakeDesktop::with_monitors(vec![MonitorInfo {
                id: "primary".into(),
                bounds: rect,
                scale_factor: 1.,
                primary: true,
                work_area: None,
            }])
            .unwrap(),
        );
        let w = |id: &str| WindowInfo {
            id: id.into(),
            title: "Page".into(),
            app: Some("Browser".into()),
            editable: None,
            bounds: Some(if case == "brief-menu-outside" {
                Rect {
                    width: 1600,
                    ..rect
                }
            } else {
                rect
            }),
        };
        d.set_active_window(Some(w("A")));
        d.set_frame(page(false)).unwrap();
        let io = Arc::new(Harness::default());
        let mut cfg = config();
        cfg.execution_mode = ExecutionMode::Standard;
        let c = start_control(
            cfg,
            d.clone(),
            io.clone(),
            None,
            ModelBundle {
                speech: io.clone(),
                brain: b,
                capabilities: Default::default(),
                decider: Arc::new(LocalDecider::default()),
                motor: motor::build(&fixture::profile("direct", None), None).unwrap(),
                verify: verify::build(&fixture::profile("os", None), None).unwrap(),
            },
        )
        .await
        .unwrap();
        c.command("Use the button at the center of the test page".into())
            .await
            .unwrap();
        let (s, r) = get_request(&l).await;
        assert!(!shows_popup(&r));
        let mut modal = page(case != "brief-menu-outside");
        if case == "brief-menu-outside" {
            for y in 784..816 {
                for x in 1680..1860 {
                    modal.put_pixel(x, y, Rgba([30, 50, 180, 255]));
                }
            }
        }
        let plain = page(false);
        if case == "same-HWND" || case == "new-HWND" {
            d.set_frame(modal.clone()).unwrap();
        }
        if case == "new-HWND" {
            d.set_active_window(Some(w("B")));
        }
        send_tool(
            s,
            Some((
                "first",
                "click",
                json!({"target":{"point":{"x":0.5,"y":0.5}}}),
            )),
        )
        .await;
        let pending = if matches!(
            case,
            "late" | "brief" | "brief-menu-outside" | "highlight-then-popup"
        ) {
            let d = d.clone();
            Some(tokio::spawn(async move {
                timeout(Duration::from_secs(6), async {
                    while d.recorded().is_empty() {
                        sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .unwrap();
                if case == "highlight-then-popup" {
                    let mut highlight = plain.clone();
                    for y in 519..561 {
                        for x in 900..1020 {
                            highlight.put_pixel(x, y, Rgba([125, 160, 210, 255]));
                        }
                    }
                    d.set_frame(highlight).unwrap();
                }
                sleep(Duration::from_millis(200)).await;
                d.set_frame(modal).unwrap();

                if matches!(case, "brief" | "brief-menu-outside") {
                    sleep(Duration::from_millis(120)).await;
                    d.set_frame(plain).unwrap();
                }
            }))
        } else {
            None
        };
        let (s, r) = get_request(&l).await;
        if let Some(p) = pending {
            p.await.unwrap();
        }
        if case == "after-sample" {
            d.set_frame(page(true)).unwrap();
        }
        let after = shows_popup(&r);
        let frames = d.observations();
        let samples = frames
            .iter()
            .map(|o| {
                let x = if case == "brief-menu-outside" {
                    1770
                } else {
                    960
                };
                let y = if case == "brief-menu-outside" {
                    800
                } else {
                    540
                };
                let pixel = o.frame.get_pixel(x, y);
                (
                    o.observation_id,
                    o.captured_at
                        .saturating_duration_since(frames[0].captured_at)
                        .as_millis(),
                    pixel[2] > 130 && pixel[0] < 80,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            after,
            case != "after-sample",
            "next screenshot: {case}, recorded {:?}, frames (id, ms, popup): {samples:?}",
            d.recorded()
        );
        if matches!(case, "same-HWND" | "new-HWND") {
            assert!(
                r.to_string().contains("stale_target"),
                "{case}: expected stale_target"
            );
        }
        if case == "after-sample" {
            assert!(
                r.to_string().contains("Verification used observation"),
                "separate verification and live image IDs"
            );
        }
        assert_eq!(
            d.recorded().len(),
            usize::from(!matches!(case, "same-HWND" | "new-HWND")),
            "{case}"
        );
        // After the HTTP request went out, a popup either appeared or
        // disappeared. A click from that image must not hit the new layer.
        let changed_again = matches!(case, "brief" | "brief-menu-outside" | "after-sample");
        let temporary = case == "brief-menu-outside" && !samples.last().unwrap().2;
        if temporary {
            assert!(
                r.to_string().contains("temporary change"),
                "mark transient evidence"
            );
        }
        let tool = if changed_again {
            (
                "second",
                "click",
                if case == "brief-menu-outside" {
                    json!({"target":{"point":{"x":0.92,"y":0.74}}})
                } else {
                    json!({"target":{"point":{"x":0.55,"y":0.5}}})
                },
            )
        } else {
            ("second", "inspect", json!({}))
        };
        send_tool(s, Some(tool)).await;
        let (s, r) = get_request(&l).await;
        let latest = shows_popup(&r);
        send_tool(s, None).await;
        assert_eq!(
            latest,
            !matches!(case, "brief" | "brief-menu-outside"),
            "latest screenshot: {case}"
        );
        if changed_again {
            let code = if temporary {
                "observation_expired"
            } else {
                "stale_target"
            };
            assert!(r.to_string().contains(code), "{case}: expected {code}");
            assert_eq!(d.recorded().len(), 1, "unexpected second click: {case}");
        }
        let _ = c.stop().await;
    }
}
