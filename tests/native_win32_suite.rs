#[cfg(not(windows))]
use flydive::subprocess;
use flydive::{control, desktop, i18n, overlay, surface, tray};
#[path = "control_support.rs"]
pub mod support;
#[path = "../src/tray/win32.rs"]
pub mod win32;
use tray::TrayAvailability::{Available, Unavailable};

use desktop::{
    AppCoverage, DesktopError, MonitorInfo, MouseButton, PressedKeys, Rect, semantic, win32_plan,
};

// Compile the private, OS-independent Win32 rules and their unit regressions
// in this acceptance target. On non-Windows this also brings in the actual UIA
// request/reply and protected-node tests from semantic/uia.rs.
#[path = "../src/desktop/focus.rs"]
pub mod focus;
use focus::{FocusCandidate, FocusMatch};
#[path = "../src/desktop/win32/plan.rs"]
pub mod plan_contract;

// Keep job membership and a potentially blocking accessibility provider out
// of the test runner. A filter typo must not turn zero executed probes green.
#[cfg(windows)]
fn isolated_probe(test: &str) -> bool {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            test,
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("FLYDIVE_WIN32_PROBE", test)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("{test} exceeded the 15 s child deadline");
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    eprint!("{report}");
    output.status.success() && report.contains("1 passed")
}

// Windows builds run the same tests in the library against windows-sys.
// Supply only the WinUser.h constants needed by the portable hook decoder here.
#[cfg(not(windows))]
mod input {
    use flydive::desktop::{F8Edge, InputEvent, InputKind, InputSource, Rect};

    const VK_ESCAPE: u16 = 0x1b;
    const VK_F8: u16 = 0x77;
    const VK_RETURN: u16 = 0x0d;
    const VK_CONTROL: u16 = 0x11;
    const VK_LCONTROL: u16 = 0xa2;
    const VK_RCONTROL: u16 = 0xa3;
    const LLKHF_INJECTED: u32 = 0x10;
    const LLKHF_LOWER_IL_INJECTED: u32 = 0x02;
    const LLKHF_UP: u32 = 0x80;
    const LLMHF_INJECTED: u32 = 0x01;
    const LLMHF_LOWER_IL_INJECTED: u32 = 0x02;

    include!("../src/desktop/win32/input.rs");

    #[tokio::test(start_paused = true)]
    async fn hook_slow_motion_excludes_injected_jumps_and_clears() {
        for (flags, expected) in [
            (0, InputSource::Physical),
            (LLMHF_INJECTED, InputSource::ExternalInjected),
        ] {
            let cursor = Cell::new((100, 50));
            let mut samples = Vec::new();
            for step in super::SLOW_STEPS {
                let (x, y) = cursor.get();
                for (marker, jump) in [(MARKER, 80), (0, -80)] {
                    let (source, _) = mouse_sample(&cursor, (x + jump, y), LLMHF_INJECTED, marker);
                    assert!(!source.may_interrupt(false));
                }
                let (source, kind) = mouse_sample(&cursor, (cursor.get().0 + step, y), flags, 0);
                samples.push(InputEvent {
                    source,
                    kind,
                    server_time_ms: None,
                    at: Instant::now(),
                });
            }
            super::check_slow_motion(&samples, expected).await;
        }
    }

    #[test]
    fn trusted_card_wheel_requires_a_fresh_matching_hook_hit_in_the_viewport() {
        let wheel = |presentation_id, time, delta| ReviewWheel {
            hit: ReviewScrollHit {
                window: 5,
                presentation_id,
                desktop_review: true,
                viewport: Rect {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 50,
                },
            },
            time,
            screen: (-300, 400),
            delta,
        };
        let mut queue = VecDeque::new();
        let valid = || wheel(1, 42, 120);
        assert!(!valid().take(&mut queue, 5, (10, 20)));
        queue.push_back(valid());
        assert!(!valid().take(&mut queue, 5, (10, 70)));
        assert!(!valid().take(&mut queue, 6, (10, 20)));
        assert!(!wheel(2, 42, 120).take(&mut queue, 5, (10, 20)));
        assert!(!wheel(1, 41, 120).take(&mut queue, 5, (10, 20)));
        assert!(!wheel(1, 42, -120).take(&mut queue, 5, (10, 20)));
        assert!(valid().take(&mut queue, 5, (10, 20)));
        assert!(!valid().take(&mut queue, 5, (10, 20)));
    }
}

// #259b. Opposing jitter, the exact deadband, an idle gap, then seven
// single-pixel reports. Replay the hook's decoded samples with a controlled
// receipt clock because WH_MOUSE_LL does not supply a server interval here.
const SLOW_STEPS: [i32; 16] = [1, -1, -1, 1, -1, 1, 1, -1, 6, 1, 1, 1, 1, 1, 1, 1];

async fn check_slow_motion(samples: &[desktop::InputEvent], source: desktop::InputSource) {
    use control::{PauseCause, SessionState};
    use desktop::{InputKind, InputSource};
    use std::{sync::Arc, time::Duration};
    assert_eq!(samples.len(), SLOW_STEPS.len());
    let external = source == InputSource::ExternalInjected;
    for hz in [45, 50, 55, 89] {
        let io = Arc::new(support::Harness::default());
        let mut config = support::config();
        config.interrupt_on_external_input = external;
        let owner = io.start_with_config(config).await;
        owner.command("watch".into()).await.unwrap();
        let start = tokio::time::Instant::now();
        for (i, (sample, step)) in samples.iter().zip(SLOW_STEPS).enumerate() {
            assert_eq!(sample.source, source);
            assert_eq!(
                sample.kind,
                InputKind::Motion {
                    dx: f64::from(step),
                    dy: 0.
                }
            );
            assert_eq!(sample.server_time_ms, None);
            let gap = if i >= 9 { 250_000 } else { 0 };
            let at = start + Duration::from_micros(gap + i as u64 * 1_000_000 / hz);
            io.input.push(desktop::InputEvent {
                at,
                ..sample.clone()
            });
            let state = owner.status().await.unwrap();
            if i + 1 < samples.len() {
                assert_eq!(state.state, SessionState::Running, "{hz} units/s at {i}");
            } else {
                assert_eq!(state.state, SessionState::Paused);
                assert_eq!(
                    state.pause_cause,
                    Some(if external {
                        PauseCause::ExternalInput
                    } else {
                        PauseCause::PhysicalTakeover
                    })
                );
                owner.resume().await.unwrap();
                owner.command("continue".into()).await.unwrap();
                io.input.push(desktop::InputEvent {
                    at: at + Duration::from_millis(1),
                    ..sample.clone()
                });
                assert_eq!(owner.status().await.unwrap().state, SessionState::Running);
            }
        }
        owner.stop().await.unwrap();
    }
}

// Watch::on_mouse truncates whole detents toward zero and preserves the
// sign of every smaller nonzero report. There is no residual across messages.
fn wheel_cases() -> impl Iterator<Item = (i32, i32)> {
    [
        (1, 1),
        (15, 1),
        (30, 1),
        (60, 1),
        (119, 1),
        (120, 1),
        (240, 2),
    ]
    .into_iter()
    .flat_map(|(raw, delta)| [(raw, delta), (-raw, -delta)])
}

#[tokio::test(start_paused = true)]
async fn wheel_takeover_requires_nonzero_steps_and_an_eligible_source() {
    use control::{PauseCause, SessionState};
    use desktop::{InputEvent, InputKind, InputSource};
    for (raw, delta) in wheel_cases().chain([(0, 0)]) {
        let io = std::sync::Arc::new(support::Harness::default());
        let owner = io.start().await;
        owner.command("watch".into()).await.unwrap();
        for source in [
            InputSource::Synthetic,
            InputSource::ExternalInjected,
            InputSource::Physical,
        ] {
            io.input.push(InputEvent {
                kind: InputKind::Scroll { delta },
                source,
                at: tokio::time::Instant::now(),
                server_time_ms: None,
            });
            let state = owner.status().await.unwrap();
            if source == InputSource::Physical && delta != 0 {
                assert_eq!(
                    state.pause_cause,
                    Some(PauseCause::PhysicalTakeover),
                    "raw={raw}"
                );
            } else {
                assert_eq!(state.state, SessionState::Running, "raw={raw}");
            }
        }
        owner.stop().await.unwrap();
    }
}

#[test]
fn failed_modifier_rollback_retries_only_outstanding_strokes() {
    let mut keys = PressedKeys::default();
    // Preserve both the virtual key and its press-time extended scan code.
    let strokes = [(0x11, 0x1d), (0xa5, 0xe038), (0x10, 0x2a), (0x51, 0x10)];
    let mut attempts = Vec::new();
    let result = keys.press("@", strokes, |stroke, down| {
        attempts.push((stroke, down));
        match (stroke.0, down) {
            (0x51, true) => Err("press"),
            (0xa5 | 0x11, false) => Err("rollback"),
            _ => Ok(()),
        }
    });
    assert_eq!(result, Err("press"));
    assert_eq!(
        &attempts[4..],
        &[
            (strokes[2], false),
            (strokes[1], false),
            (strokes[0], false)
        ]
    );
    assert!(keys.held("@"));
    assert_eq!(keys.strokes().copied().collect::<Vec<_>>(), strokes[..2]);
    let mut retry = Vec::new();
    assert_eq!(
        keys.release("@", |stroke| {
            retry.push(stroke);
            if stroke == strokes[0] {
                Err("busy")
            } else {
                Ok(())
            }
        }),
        Err("busy")
    );
    assert_eq!(retry, [strokes[1], strokes[0]]);
    assert!(keys.held("@"));
    keys.release("@", |stroke| {
        assert_eq!(stroke, strokes[0]);
        Ok::<_, &str>(())
    })
    .unwrap();
    assert!(!keys.held("@"));
    assert!(keys.strokes().next().is_none());
    keys.release::<()>("@", |_| panic!("already released stroke"))
        .unwrap();
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[tokio::test(start_paused = true)]
async fn cropped_mixed_dpi_actions_land_on_the_observed_monitor_after_sendinput_scaling() {
    use flydive::desktop::{
        CaptureRequest, DesktopBackend, FakeDesktop, InputKind, MonitorInfo, MouseButton,
        NormPoint, Primitive,
    };
    use futures::{StreamExt, poll};
    use tokio_util::sync::CancellationToken;

    let d = FakeDesktop::with_monitors(vec![
        MonitorInfo {
            id: "main".into(),
            bounds: rect(0, 0, 192, 108),
            scale_factor: 1.0,
            primary: true,
            work_area: None,
        },
        MonitorInfo {
            id: "left".into(),
            bounds: rect(-256, -36, 256, 144),
            scale_factor: 1.5,
            primary: false,
            work_area: None,
        },
    ])
    .unwrap();
    let desk = d.observe(Default::default()).await.unwrap().bounds;
    assert_eq!(desk, rect(-256, -36, 448, 144));
    let decode = |v, origin, extent| {
        let absolute = win32_plan::absolute(v, origin, extent).unwrap();
        origin + ((absolute as u32 * extent) >> 16) as i32
    };
    let mut cursor = (desk.x, desk.y);
    let mut events = d.events();
    let start = NormPoint { x: 0., y: 0. };
    let center = NormPoint { x: 0.5, y: 0.5 };
    let end = NormPoint { x: 1., y: 1. };
    let button = MouseButton::Left;
    for (id, first, mid, last) in [
        ("left", (-256, -36), (-128, 36), (-1, 107)),
        ("main", (0, 0), (96, 54), (191, 107)),
    ] {
        let crop = d
            .observe(CaptureRequest {
                monitor_id: Some(id.into()),
                max_size: Some((48, 27)),
            })
            .await
            .unwrap();
        assert_eq!(crop.frame.dimensions(), (48, 27));
        // Replay the shared driver's physical motions through the Win32 16-bit
        // virtual desktop axis. Check the pointer at each press, release and wheel.
        for (action, expected) in [
            (Primitive::Move { point: center }, vec![mid]),
            (
                Primitive::Click {
                    point: end,
                    button,
                    count: 1,
                },
                vec![last, last],
            ),
            (
                Primitive::Drag {
                    from: start,
                    to: center,
                    button,
                    via: vec![],
                },
                vec![first, mid],
            ),
            (
                Primitive::Scroll {
                    target: end,
                    delta: 1,
                },
                vec![last],
            ),
        ] {
            let moving = matches!(action, Primitive::Move { .. });
            d.apply(crop.observation_id, action, CancellationToken::new())
                .await
                .unwrap();
            let mut actual = Vec::new();
            while let std::task::Poll::Ready(Some(event)) = poll!(events.next()) {
                match event.unwrap().kind {
                    InputKind::Motion { dx, dy } => {
                        cursor.0 = decode(cursor.0 + dx as i32, desk.x, desk.width);
                        cursor.1 = decode(cursor.1 + dy as i32, desk.y, desk.height);
                    }
                    InputKind::Button { .. } | InputKind::Scroll { .. } => actual.push(cursor),
                    _ => unreachable!(),
                }
            }
            if moving {
                actual.push(cursor);
            }
            assert_eq!(actual, expected, "{id}");
        }
    }
}

#[test]
fn primary_button_swap_exchanges_only_left_and_right() {
    use MouseButton::*;
    for (button, swapped) in [(Left, Right), (Right, Left), (Middle, Middle)] {
        assert_eq!(win32_plan::physical_button(button, false), button);
        assert_eq!(win32_plan::physical_button(button, true), swapped);
    }
}

#[test]
fn only_windows_that_take_mouse_messages_are_sent_them() {
    use win32_plan::{MouseInput::*, button_message, drags_by_message, mouse_input};
    for (hit, root, expected) in [
        (
            "Chrome_RenderWidgetHostHWND",
            "Chrome_WidgetWin_1",
            Messages,
        ),
        ("DirectUIHWND", "CabinetWClass", Messages),
        ("#32768", "#32768", Messages),
        // A classic control inside a modern window still takes messages.
        ("RichEditD2DPT", "Notepad", Messages),
        ("HwndWrapper[App;;1]", "HwndWrapper[App;;1]", Automation),
        (
            "Windows.UI.Core.CoreWindow",
            "ApplicationFrameWindow",
            Automation,
        ),
        (
            "Microsoft.UI.Content.DesktopChildSiteBridge",
            "CabinetWClass",
            Automation,
        ),
        // The Win+X menu. It ignored three presses on Sleep.
        (
            "Xaml_WindowedPopupClass",
            "Xaml_WindowedPopupClass",
            Automation,
        ),
        ("MSTaskSwWClass", "Shell_TrayWnd", System),
        ("UnityWndClass", "UnityWndClass", System),
    ] {
        assert_eq!(mouse_input(hit, root), expected, "{hit}");
    }
    assert!(drags_by_message("Chrome_RenderWidgetHostHWND") && drags_by_message("Edit"));
    // Explorer would drop a file at the user's pointer.
    assert!(!drags_by_message("DirectUIHWND") && !drags_by_message("SysListView32"));
    assert_eq!(button_message(MouseButton::Left, true, false), 0x201);
    assert_eq!(button_message(MouseButton::Left, true, true), 0x203);
    assert_eq!(button_message(MouseButton::Right, false, true), 0x205);
}

#[test]
fn dirty_union_clips_before_merging_and_upload_skips_gaps() {
    let damage = [
        rect(-1, -2, 3, 3),
        rect(3, 2, 9, 4),
        rect(1, 1, 0, 1),
        rect(8, 1, 1, 1),
    ];
    let mut dst = [0xaa; 48];
    let src = [1, 2, 3, 4].repeat(12);
    let union = win32_plan::dirty_union(4, 3, &damage, |r| {
        win32_plan::copy_bgra(&mut dst, &src, 4, r);
    });
    assert_eq!(union, Some(rect(0, 0, 4, 3)));
    assert_eq!(&dst[..8], &[3, 2, 1, 4, 3, 2, 1, 4]);
    assert_eq!(&dst[8..44], &[0xaa; 36]);
    assert_eq!(&dst[44..], &[3, 2, 1, 4]);
    assert_eq!(
        win32_plan::dirty_union(4, 3, &damage[2..], |_| panic!()),
        None
    );
    assert_eq!(
        win32_plan::dirty_union(4, 3, &[rect(2, 1, 1, 1)], |_| {}),
        Some(rect(2, 1, 1, 1))
    );
}

#[test]
fn pill_hits_only_the_local_interactive_region() {
    let region = Some(rect(7, 5, 20, 12));
    for (x, y) in [(7, 5), (26, 16), (12, 10)] {
        assert!(win32_plan::pill_hit(region, x, y));
        assert!(!win32_plan::pill_hit(None, x, y));
    }
    for (x, y) in [(-1, 5), (6, 5), (7, 4), (27, 5), (7, 17)] {
        assert!(!win32_plan::pill_hit(region, x, y));
    }
}

#[test]
fn explorer_restart_republishes_registration_and_menu_uses_latest_locale() {
    let (status, rx) = tokio::sync::watch::channel(Unavailable);
    let mut registrations = 0;
    for (ok, expected) in [(true, Available), (false, Unavailable), (true, Available)] {
        win32::taskbar_created(&status, || {
            registrations += 1;
            ok
        });
        assert_eq!(*rx.borrow(), expected);
    }
    assert_eq!(registrations, 3);
    let mut panel = overlay::panel::QuickPanel::default();
    panel.settings.locale = i18n::Locale::En;
    assert_eq!(
        win32::labels(&panel),
        ["Quick controls", "Open console", "Quit"]
    );
    panel.settings.locale = i18n::Locale::ZhCn;
    assert_eq!(win32::labels(&panel), ["快捷控制", "打开控制台", "退出"]);
    assert!(win32::replay_label(&panel).is_none());
    let id = uuid::Uuid::new_v4();
    panel.last_trace = Some((id, 42));
    assert_eq!(win32::replay_label(&panel), Some(("回放上次轨迹", id, 42)));
    panel.permission_pending = true;
    assert!(win32::replay_label(&panel).is_none());
}

#[test]
fn tray_recording_entry_tracks_the_acknowledged_snapshot() {
    use flydive::recording::RecordingState::*;
    use overlay::PanelAction::*;
    let mut panel = overlay::panel::QuickPanel::default();
    panel.settings.locale = i18n::Locale::Ru;
    let catalog = i18n::I18nCatalog::new(panel.settings.locale);
    for (state, label, action) in [
        (Idle, i18n::MsgKey::RecStart, StartRecording),
        (Failed, i18n::MsgKey::RecStart, StartRecording),
        (Recording, i18n::MsgKey::RecStop, StopRecording),
        (ProtectedPaused, i18n::MsgKey::RecStop, StopRecording),
    ] {
        panel.recording.state = state;
        let items = win32::menu_items(&panel);
        assert_eq!(items.last(), Some(&(catalog.text(label), action)));
        assert_eq!(items.len(), 4);
    }
    panel.recording.state = Unavailable;
    assert_eq!(win32::menu_items(&panel).len(), 3);
}

#[test]
fn helmet_has_a_vermilion_shell_dark_port_and_matching_msb_first_mask() {
    for size in [16, 24, 32, 48] {
        let (pixels, mask) = win32::helmet(size);
        let stride = size.div_ceil(16) * 2;
        assert_eq!(pixels.len(), size * size);
        assert_eq!(mask.len(), stride * size);
        assert_eq!(pixels[0], [0; 4]);
        assert_eq!(
            pixels[(size * 3 / 16) * size + size / 2],
            [40, 78, 217, 255]
        );
        assert_eq!(pixels[(size / 2) * size + size / 2], [24, 21, 20, 255]);
        assert!(pixels.iter().any(|p| (1..255).contains(&p[3])));
        for (i, pixel) in pixels.iter().enumerate() {
            let x = i % size;
            let transparent = mask[(i / size) * stride + x / 8] & (0x80 >> (x % 8)) != 0;
            assert_eq!(transparent, pixel[3] == 0);
            assert!(pixel[..3].iter().all(|c| *c <= pixel[3]));
        }
    }
}

#[test]
fn successful_rollback_leaves_the_surrounding_chord_intact() {
    let mut keys = PressedKeys::default();
    keys.press("Ctrl", [0x11], |_, _| Ok::<_, ()>(())).unwrap();
    assert_eq!(
        keys.press("!", [0x10, 0x31], |vk, down| {
            if down && vk == 0x31 {
                Err("failed")
            } else {
                Ok(())
            }
        }),
        Err("failed")
    );
    assert!(!keys.held("!"));
    assert!(keys.held("Ctrl"));
    assert_eq!(keys.strokes().copied().collect::<Vec<_>>(), [0x11]);
}

#[test]
fn partial_rows_use_full_source_stride_and_preserve_alpha() {
    let mut dst = [0; 64];
    let src: Vec<u8> = (0..64).collect();
    let union = win32_plan::dirty_union(4, 4, &[rect(1, 1, 1, 2), rect(3, 2, 8, 1)], |r| {
        win32_plan::copy_bgra(&mut dst, &src, 4, r);
    });
    assert_eq!(union, Some(rect(1, 1, 3, 2)));
    assert_eq!(&dst[20..24], &[22, 21, 20, 23]);
    assert_eq!(&dst[36..48], &[38, 37, 36, 39, 0, 0, 0, 0, 46, 45, 44, 47]);
    assert_eq!(&dst[48..], &[0; 16]);
}

#[test]
fn known_folder_start_id_only_matches_the_registered_id() {
    use win32_plan::{AppTarget, StartApp, app_target, executable, start_app};
    let id = r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe";
    assert_eq!(app_target(id).unwrap(), AppTarget::Name(id));
    assert_eq!(executable(id, &[], |_| panic!("not an App Path")), None);
    let mut apps = vec![StartApp {
        name: id.into(),
        id: "Other!App".into(),
    }];
    assert_eq!(start_app(id, &apps), None);
    apps.push(StartApp {
        name: "Notepad".into(),
        id: id.into(),
    });
    assert_eq!(start_app(&id.to_lowercase(), &apps), Some(id));
    for invalid in [r"{bad}\notepad.exe", &format!(r"{id}\..\other.exe")] {
        assert!(app_target(invalid).is_err());
    }
}

#[test]
fn layered_window_swaps_red_blue_once_and_preserves_coverage() {
    let mut dst = [0xff; 8];
    win32_plan::copy_bgra(&mut dst, &[128, 0, 0, 128, 0, 0, 0, 0], 2, rect(0, 0, 2, 1));
    assert_eq!(dst, [0, 0, 128, 128, 0, 0, 0, 0]);
}

#[test]
fn helper_is_contained_before_its_first_instruction_and_teardown_kills_the_job() {
    // This is a source-order contract. The Windows runtime test below checks
    // actual Job Object membership and descendant lifetime independently.
    let source = include_str!("../src/subprocess/windows.rs");
    let job = source.split_once("fn job()").unwrap().1;
    assert!(
        job.contains(
            "limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE"
        )
    );
    let spawn = source
        .split_once("pub(super) fn spawn(")
        .unwrap()
        .1
        .split_once("pub(super) fn available(")
        .unwrap()
        .0;
    let index = |needle| {
        spawn
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle}"))
    };
    assert!(index("let job = job()?") < index("CreateProcessW("));
    assert!(index("PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize") < index("CreateProcessW("));
    assert!(index("CreateProcessW(") < index("CREATE_SUSPENDED"));
    assert!(index("CREATE_SUSPENDED") < index("AssignProcessToJobObject("));
    assert!(index("AssignProcessToJobObject(") < index("ResumeThread("));
    let failed = &spawn[index("AssignProcessToJobObject(")..];
    assert!(failed.contains("TerminateProcess(child.as_raw_handle(), 1)"));
    assert!(failed.contains("HelperError::ContainmentUnavailable"));
    let teardown = source.split_once("impl Drop for Process").unwrap().1;
    assert!(teardown.contains("TerminateJobObject(self.job.as_raw_handle(), 1)"));
    assert_eq!(teardown.matches("WaitForSingleObject(").count(), 2);
}

#[test]
fn uia_protection_uses_the_unsupported_sentinel_before_boolean_conversion() {
    // The portable UIA wire tests run via plan_contract. This checks the
    // native-only property read and classification that feed those replies.
    let source = include_str!("../src/desktop/semantic/uia.rs");
    let boolean = source.split_once("fn boolean(").unwrap().1;
    let (read, check) = boolean.split_once("fn checked_boolean(").unwrap();
    assert!(read.contains("GetCurrentPropertyValueEx(property, true)"));
    assert!(read.contains("checked_boolean(uia, &value)"));
    let classify = check.split_once("fn focused_entry(").unwrap().0;
    let sentinel = classify.find("CheckNotSupported(value)").unwrap();
    let unsupported = classify.find("Err(EntryReason::Unsupported)").unwrap();
    let tag = classify.find("value.vt() != VT_BOOL").unwrap();
    let conversion = classify.find("bool::try_from(value)").unwrap();
    assert!(sentinel < unsupported && unsupported < tag && tag < conversion);
    assert!(classify.contains("Err(EntryReason::NoValue)"));
}

#[test]
fn url_route_uses_the_sta_shell_call_after_the_final_cancellation_check() {
    let control = include_str!("../src/control/native.rs");
    let dispatch = control
        .split_once("pub(super) async fn dispatch(")
        .unwrap()
        .1;
    let native_url = dispatch
        .find(".open_url(target, work.ctx.cancellation_token.clone())")
        .unwrap();
    assert!(native_url < dispatch.find("work.wait(launch(intent, target))").unwrap());
    let desktop = include_str!("../src/desktop/win32.rs");
    assert!(desktop.contains("Box::pin(launcher::dispatch_url(url, cancel))"));
    let launcher = include_str!("../src/desktop/win32/launcher.rs");
    let dispatch = launcher
        .split_once("pub(super) async fn dispatch_url(")
        .unwrap()
        .1
        .split_once("impl Launcher")
        .unwrap()
        .0;
    assert!(dispatch.contains("let url = web_url(url)?"));
    assert!(dispatch.contains("shell_execute(Destination::Url(url), ready)"));
    assert!(!dispatch.contains("Command::"));
    let shell = launcher.split_once("fn shell_execute(").unwrap().1;
    assert!(shell.contains("CoInitializeEx(null(), COINIT_APARTMENTTHREADED)"));
    assert!(shell.contains("Destination::Url(url) => wide(url)"));
    assert!(shell.find("if !ready()").unwrap() < shell.find("ShellExecuteExW(&mut info)").unwrap());
}

#[test]
fn excluded_untitled_window_outside_the_roi_still_blocks_the_capture_source() {
    use AppCoverage::{Covered, Excluded, Uncertain};
    let source = rect(-1920, -100, 1920, 1080);
    let roi = rect(-1900, -80, 200, 200);
    let untitled = rect(-200, 10, 200, 300);
    let apps = ["Private.exe".into()];
    let identify = || Some("PRIVATE.EXE".into());
    let forbidden_probe = || panic!("disjoint window or empty exclusion list");
    assert_eq!(
        plan_contract::window_coverage(source, None, &[], forbidden_probe),
        Covered
    );
    assert_eq!(
        plan_contract::window_coverage(roi, Some(untitled), &apps, forbidden_probe),
        Covered
    );
    assert_eq!(
        plan_contract::window_coverage(source, Some(untitled), &apps, identify),
        Excluded
    );
    assert_eq!(
        plan_contract::window_coverage(source, Some(untitled), &apps, || None),
        Uncertain
    );
    assert_eq!(
        plan_contract::window_coverage(source, None, &apps, forbidden_probe),
        Uncertain
    );
    let adjacent = rect(0, 0, 1920, 1080);
    assert_eq!(
        plan_contract::window_coverage(adjacent, Some(untitled), &apps, forbidden_probe),
        Covered
    );
    assert!(semantic::app_excluded(&apps, || Some("private.EXE")));
    assert!(semantic::app_excluded::<&str>(&apps, || None));
    assert!(!semantic::app_excluded(&apps, || Some(
        "Private.exe.viewer"
    )));
    let candidate = FocusCandidate {
        id: "0x1234".into(),
        title: String::new(),
        app: Some("private.exe".into()),
        class: Some("Edit".into()),
    };
    assert!(candidate.excluded(&apps));
    assert!(candidate.excluded(&["EDIT".into()]));
    assert!(!candidate.excluded(&["Viewer.exe".into()]));
}

#[test]
fn visible_frame_border_changes_preflight_without_rebasing_capture_pixels() {
    use desktop::{
        CheckResult, ObservationRef, ObservationStamp, ObservationViewport, SurfaceEvidence,
        TargetBinding, ViewId, WindowGeometry, WindowIdentity, viewport::ResolvedPoint,
    };
    use surface::{SurfaceBindingRef, SurfaceKind};

    let source = rect(-1920, -300, 1920, 1080);
    let stamp = ObservationStamp {
        observation: ObservationRef {
            surface_id: 1,
            observation_id: 7.try_into().unwrap(),
        },
        acquired_at: tokio::time::Instant::now(),
        bounds: source,
        raster: (960, 540),
        topology_revision: 12,
        layout_revision: 12,
        source_revision: 0,
        scene_revision: 1,
    };
    let view = ObservationViewport::new(ViewId(1), &stamp, source, (480, 270), vec![]).unwrap();
    let geometry = WindowGeometry {
        outer_bounds: rect(-1808, -208, 216, 116),
        visible_frame_bounds: Some(rect(-1800, -200, 200, 100)),
    };
    let window = WindowIdentity {
        id: "0x1234".into(),
        app: Some("editor.exe".into()),
        process_id: Some(49),
        lifetime: Some("12345".into()),
    };
    assert_eq!(view.source_bounds, source);
    assert_eq!(view.to_source_pixel((0, 0)).unwrap(), (-1920, -300));
    assert_eq!(view.to_source_pixel((479, 269)).unwrap(), (-1, 779));
    let evidence = SurfaceEvidence {
        binding: SurfaceBindingRef {
            surface_id: 1,
            binding_generation: 2,
        },
        topology_revision: 12,
        layout_revision: 12,
        source_revision: 0,
        foreground: Some(window.clone()),
        geometry: Some(geometry),
        hit: Some(window),
    };
    for (anchor, expected) in [
        ((-1808, -180), CheckResult::Changed), // invisible resize border
        ((-1800, -180), CheckResult::Matched),
        ((-1601, -101), CheckResult::Matched),
        ((-1600, -120), CheckResult::Changed), // half-open visible edge
    ] {
        let target = TargetBinding {
            observation: stamp.observation,
            evidence: evidence.clone(),
            anchor: Some(anchor),
        };
        let point = ResolvedPoint {
            anchor,
            region: None,
        };
        assert_eq!(
            target.check(SurfaceKind::Native, None, &evidence, Some(&point)),
            expected
        );
    }
    let target = TargetBinding {
        observation: stamp.observation,
        evidence: evidence.clone(),
        anchor: Some((-1700, -150)),
    };
    let point = ResolvedPoint {
        anchor: target.anchor.unwrap(),
        region: None,
    };
    let mut changed = evidence;
    changed
        .geometry
        .as_mut()
        .unwrap()
        .visible_frame_bounds
        .as_mut()
        .unwrap()
        .x += 1;
    assert_eq!(
        target.check(SurfaceKind::Native, None, &changed, Some(&point)),
        CheckResult::Changed
    );
    changed.geometry.as_mut().unwrap().visible_frame_bounds = None;
    assert_eq!(
        target.check(SurfaceKind::Native, None, &changed, Some(&point)),
        CheckResult::Unavailable
    );
}

#[test]
#[ignore = "requires unpacked official Windows x64 baseline and candidate release executables"]
fn official_windows_release_budget_from_unpacked_artifacts() {
    use std::io::Read;

    // OpenSpec design.md records v0.4.2 Release 50836569114 (d05fa9a9) at
    // 14.87 MiB for official Windows x64. The GNU-aligned baseline is a
    // separate 12,515,328 B measurement; never compare a debug test binary.
    let size = |variable: &str| {
        let path = std::env::var_os(variable)
            .unwrap_or_else(|| panic!("set {variable} to the unpacked release .exe"));
        let mut file = std::fs::File::open(path).unwrap();
        let mut signature = [0; 2];
        file.read_exact(&mut signature).unwrap();
        assert_eq!(&signature, b"MZ");
        file.metadata().unwrap().len()
    };
    const MIB: u64 = 1024 * 1024;
    let baseline = size("FLYDIVE_W39_OFFICIAL_V042_EXE");
    assert_eq!(format!("{:.2}", baseline as f64 / MIB as f64), "14.87");
    let candidate = size("FLYDIVE_W39_OFFICIAL_CANDIDATE_EXE");
    let growth = candidate.saturating_sub(baseline);
    let review = candidate > 19 * MIB || growth > 2 * MIB;
    eprintln!(
        "official Windows baseline={baseline} B candidate={candidate} B growth={growth} B attribution_review_required={review}"
    );
    assert!(candidate <= 22_020_096, "stripped release exceeds 21 MiB");
}

#[tokio::test]
async fn url_worker_cancellation_never_waits_for_the_os_call_to_return() {
    use control::DispatchDisposition::{NotDispatched, Uncertain};
    use std::{sync::mpsc, time::Duration};
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let (called, called_rx) = oneshot::channel();
    assert_eq!(
        plan_contract::shell_worker(cancelled, move |_| {
            called.send(()).unwrap();
            Ok(())
        })
        .await
        .unwrap(),
        NotDispatched
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), called_rx)
            .await
            .unwrap()
            .is_err()
    );
    for crossed in [false, true] {
        let cancel = CancellationToken::new();
        let (entered, entered_rx) = oneshot::channel();
        let (settled, settled_rx) = oneshot::channel();
        let (resume, resume_rx) = mpsc::channel();
        let worker = tokio::spawn(plan_contract::shell_worker(cancel.clone(), move |ready| {
            let before = crossed && ready();
            entered.send(before).unwrap();
            // Keep the worker inside preparation or the OS call until the
            // caller has already received its cancellation disposition.
            resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let dispatched = if crossed { before } else { ready() };
            settled.send(dispatched).unwrap();
            Ok(())
        }));
        assert_eq!(entered_rx.await.unwrap(), crossed);
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), worker).await;
        resume.send(()).unwrap();
        assert_eq!(
            result.unwrap().unwrap().unwrap(),
            if crossed { Uncertain } else { NotDispatched }
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), settled_rx)
                .await
                .unwrap()
                .unwrap(),
            crossed
        );
    }
}

mod relinquishment {
    use super::{rect, support};
    use flydive::{
        control::{
            Action, ControlConfig, ControlHandle, GrantOwner, HeldGroup, HeldKeys, PauseCause,
            SessionState, Update, start_control,
        },
        desktop::{
            DesktopBackend, DesktopError, FakeDesktop, InputEvent, InputKind, InputSource,
            MouseButton, NormPoint, Observation, ObservationRef, Primitive, SurfaceEvidence,
            TargetBinding, WindowInfo,
        },
        models::{ModelBundle, NoopDecider},
        overlay::FakeOverlay,
    };
    use futures::{StreamExt, stream::BoxStream};
    use std::{sync::Arc, time::Duration};
    use tokio::{task::JoinHandle, time::timeout};
    use tokio_util::sync::CancellationToken;

    pub(super) async fn controller(
        desktop: Arc<dyn DesktopBackend>,
        config: ControlConfig,
    ) -> ControlHandle {
        let models = Arc::new(support::Harness::default());
        start_control(
            config,
            desktop,
            Arc::new(FakeOverlay::new()),
            None,
            ModelBundle {
                decider: Arc::new(NoopDecider),
                speech: models.clone(),
                brain: models.clone(),
                motor: models.clone(),
                verify: models.clone(),
                capabilities: models.capabilities,
            },
        )
        .await
        .unwrap()
    }

    pub(super) async fn start_wait(
        control: &ControlHandle,
    ) -> JoinHandle<Result<flydive::control::ResultMsg, flydive::control::ControlError>> {
        control
            .acquire_grant(GrantOwner::Mcp, None)
            .await
            .unwrap()
            .unwrap();
        let envelope = support::envelope(&control.status().await.unwrap());
        let handle = control.clone();
        let wait = tokio::spawn(async move {
            handle
                .submit(
                    envelope,
                    Update::Ready(Action::Wait(Duration::from_secs(30))),
                )
                .await
        });
        timeout(Duration::from_secs(2), async {
            while control.status().await.unwrap().state != SessionState::Running {
                assert!(!wait.is_finished(), "Wait ended before takeover");
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            control.status().await.unwrap().grant_owner,
            Some(GrantOwner::Mcp)
        );
        wait
    }

    pub(super) fn pin(
        desktop: &dyn DesktopBackend,
        frame: &Observation,
        anchor: Option<(i32, i32)>,
    ) -> TargetBinding {
        let binding = desktop.binding().reference;
        let foreground = desktop.window_identity(frame);
        let hit = anchor.and_then(|point| desktop.hit_window(point, foreground.as_ref()?));
        let revision = desktop.layout_revision(frame.observation_id).unwrap_or(0);
        TargetBinding {
            observation: ObservationRef {
                surface_id: binding.surface_id,
                observation_id: frame.observation_id.try_into().unwrap(),
            },
            evidence: SurfaceEvidence {
                binding,
                topology_revision: revision,
                layout_revision: revision,
                source_revision: desktop.source_revision(frame.observation_id),
                foreground,
                geometry: desktop.window_geometry(frame.observation_id),
                hit,
            },
            anchor,
        }
    }

    // A sampled drag keeps its modifier and button down across motion and a
    // waiting worker. Use the real backend ledger, including native release.
    pub(super) async fn hold_drag(
        desktop: &dyn DesktopBackend,
        frame: &Observation,
        from: (i32, i32),
        to: (i32, i32),
    ) -> Result<(), DesktopError> {
        let cancel = CancellationToken::new();
        desktop
            .press_group(
                HeldGroup::Keys {
                    keys: HeldKeys::One(["shift".into()]),
                    modifier: None,
                },
                pin(desktop, frame, None),
                cancel.clone(),
            )
            .await?;
        desktop
            .press_group(
                HeldGroup::Button {
                    button: MouseButton::Left,
                    anchor: NormPoint::from_pixel(frame.bounds, from.0, from.1)?,
                },
                pin(desktop, frame, Some(from)),
                cancel.clone(),
            )
            .await?;
        desktop
            .apply(
                frame.observation_id,
                Primitive::Move {
                    point: NormPoint::from_pixel(frame.bounds, to.0, to.1)?,
                },
                cancel,
            )
            .await?;
        Ok(())
    }

    pub(super) async fn escape_to_last_up(
        events: &mut BoxStream<'static, Result<InputEvent, DesktopError>>,
        modifier: &str,
    ) -> (tokio::time::Instant, tokio::time::Instant) {
        let mut held = [false; 2]; // modifier, left button
        let mut t0 = None;
        loop {
            let event = events.next().await.expect("input stream ended").unwrap();
            match (event.source, event.kind) {
                (InputSource::Physical, InputKind::Key { key, pressed: true })
                    if key == "Escape" =>
                {
                    assert_eq!(
                        held, [true; 2],
                        "takeover must interrupt a held drag and modifier"
                    );
                    assert!(t0.replace(event.at).is_none());
                }
                (InputSource::Synthetic, kind) => {
                    let (index, pressed) = match kind {
                        InputKind::Key { key, pressed } if key == modifier => (0, pressed),
                        InputKind::Button {
                            button: MouseButton::Left,
                            pressed,
                            ..
                        } => (1, pressed),
                        _ => continue,
                    };
                    assert_ne!(held[index], pressed, "duplicate synthetic edge {index}");
                    held[index] = pressed;
                    if pressed {
                        assert!(t0.is_none(), "new press after takeover");
                    } else {
                        let start = t0.expect("release before physical Escape");
                        if held == [false; 2] {
                            assert!(event.at >= start);
                            return (start, event.at);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) async fn assert_paused(control: &ControlHandle, desktop: &dyn DesktopBackend) {
        let status = control.status().await.unwrap();
        assert_eq!(status.state, SessionState::Paused);
        assert_eq!(status.pause_cause, Some(PauseCause::PhysicalTakeover));
        assert!(status.grant_owner.is_none());
        assert!(desktop.held_inputs().unwrap().clear());
    }

    #[tokio::test(start_paused = true)]
    async fn portable_owner_releases_held_drag_and_modifier_during_wait() {
        let desktop = Arc::new(FakeDesktop::new());
        desktop.set_active_window(Some(WindowInfo {
            id: "0x1234".into(),
            title: "W3.9 fixture".into(),
            app: Some("fixture.exe".into()),
            editable: Some(false),
            bounds: Some(rect(0, 0, 1280, 720)),
        }));
        let capability = desktop.capabilities().intervention.unwrap();
        assert_eq!(
            capability.source,
            flydive::desktop::InterventionSource::Fake
        );
        let control = controller(desktop.clone(), support::config()).await;
        let frame = desktop.observe(Default::default()).await.unwrap();
        let mut events = desktop.events();
        let wait = start_wait(&control).await;
        hold_drag(&*desktop, &frame, (100, 100), (120, 120))
            .await
            .unwrap();
        assert_eq!(desktop.held_keys(), ["shift"]);
        assert_eq!(desktop.held_buttons(), [MouseButton::Left]);
        desktop.inject_synthetic(InputKind::Key {
            key: "Escape".into(),
            pressed: true,
        });
        assert_eq!(control.status().await.unwrap().state, SessionState::Running);
        desktop.inject_physical(InputKind::Key {
            key: "Escape".into(),
            pressed: true,
        });
        let (t0, t2) = timeout(
            capability.relinquishment_bound,
            escape_to_last_up(&mut events, "shift"),
        )
        .await
        .unwrap();
        let elapsed = t2 - t0;
        assert!(
            elapsed <= capability.relinquishment_bound,
            "portable t2 - t0 = {elapsed:?}"
        );
        assert!(wait.await.unwrap().is_err());
        assert_paused(&control, &*desktop).await;
        control.stop().await.unwrap();
    }
}

#[cfg(windows)]
use flydive::subprocess::{HelperError, HelperKind, TEARDOWN_GRACE};
#[cfg(windows)]
#[path = "../src/subprocess/windows.rs"]
mod helper_process;

// Compile the real private store and its token-SID provider without making
// either implementation part of the library's public API.
#[cfg(windows)]
mod daemon {
    use flydive::daemon::InstanceMetadata;
    #[allow(dead_code)] // The pipe transport also contains the SID helpers.
    pub(crate) mod ipc {
        include!("../src/daemon/ipc/windows.rs");
    }
}
#[cfg(windows)]
#[path = "../src/private_fs/mod.rs"]
mod private_fs;

#[cfg(windows)]
mod private_store {
    use super::private_fs;
    use std::{
        fs,
        io::{self, Write},
        os::windows::{
            ffi::OsStrExt,
            fs::{OpenOptionsExt, symlink_file},
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::Path,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                BuildTrusteeWithSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetEffectiveRightsFromAclW,
                GetNamedSecurityInfoW, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW,
            },
            CreateWellKnownSid, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            SECURITY_MAX_SID_SIZE, UNPROTECTED_DACL_SECURITY_INFORMATION, WinWorldSid,
        },
        Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
                JobObjectBasicAccountingInformation, QueryInformationJobObject,
            },
            Threading::GetCurrentProcess,
        },
    };

    fn grant_everyone_read(path: &Path, protection: u32) {
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
        let mut size = SECURITY_MAX_SID_SIZE;
        let mut grant = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_READ_DATA,
            grfAccessMode: GRANT_ACCESS,
            ..Default::default()
        };
        let (mut old, mut descriptor, mut shared) = (null_mut(), null_mut(), null_mut());
        // The old ACL borrows descriptor. The new ACL and descriptor are
        // independent LocalFree allocations. Only disposable test files change.
        unsafe {
            assert_ne!(
                CreateWellKnownSid(WinWorldSid, null_mut(), sid.as_mut_ptr().cast(), &mut size),
                0
            );
            BuildTrusteeWithSidW(&mut grant.Trustee, sid.as_mut_ptr().cast());
            assert_eq!(
                GetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    &mut old,
                    null_mut(),
                    &mut descriptor
                ),
                0
            );
            assert!(!old.is_null());
            let mut rights = 0;
            assert_eq!(
                GetEffectiveRightsFromAclW(old, &grant.Trustee, &mut rights),
                0
            );
            assert_eq!(rights & FILE_READ_DATA, 0);
            let status = SetEntriesInAclW(1, &grant, old, &mut shared);
            LocalFree(descriptor);
            assert_eq!(status, 0);
            let status = SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | protection,
                null_mut(),
                null_mut(),
                shared,
                null(),
            );
            LocalFree(shared.cast());
            assert_eq!(status, 0);
        }
    }

    #[test]
    fn legacy_files_upgrade_in_place_but_shared_files_stay_untouched() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let legacy = root.path().join("legacy");
        fs::create_dir(&legacy)?;
        let config = legacy.join("flydive.toml");
        let usage = legacy.join("usage-2026-12-22.jsonl");
        let log = legacy.join("daemon.log");
        fs::write(&config, b"version=1\n")?;
        fs::write(&usage, b"{}\n")?;
        let mut original = fs::File::create(&log)?;
        original.write_all(b"previous\n")?;
        assert!(private_fs::verify_private(&original, true).is_err());
        private_fs::create_private_dir(&legacy)?;
        assert_eq!(fs::read(config)?, b"version=1\n");
        private_fs::verify_private(&private_fs::open_private_upgrading(&usage)?, true)?;
        assert_eq!(fs::read(usage)?, b"{}\n");
        private_fs::append_private_upgrading(&log)?.write_all(b"next\n")?;
        private_fs::verify_private(&original, true)?;
        assert_eq!(fs::read(&log)?, b"previous\nnext\n");
        grant_everyone_read(&log, UNPROTECTED_DACL_SECURITY_INFORMATION);
        let ledger = root.path().join("usage.jsonl");
        fs::write(&ledger, b"old")?;
        fs::hard_link(&ledger, root.path().join("alias"))?;
        for path in [log, ledger] {
            let before = fs::read(&path)?;
            for result in [
                private_fs::open_private_upgrading(&path),
                private_fs::append_private_upgrading(&path),
            ] {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            }
            assert!(private_fs::verify_private(&fs::File::open(&path)?, false).is_err());
            assert_eq!(fs::read(path)?, before);
        }
        Ok(())
    }

    #[test]
    fn private_files_reject_extra_reader_without_powershell() -> io::Result<()> {
        const TEST: &str = "private_store::private_files_reject_extra_reader_without_powershell";
        if std::env::var("FLYDIVE_WIN32_PROBE").as_deref() != Ok(TEST) {
            assert!(crate::isolated_probe(TEST));
            return Ok(());
        }
        // Job accounting includes children that already exited. It also
        // catches a short-lived shell that a process snapshot would miss.
        let job = unsafe {
            let handle = CreateJobObjectW(null(), null());
            assert!(!handle.is_null());
            let job = OwnedHandle::from_raw_handle(handle);
            assert_ne!(AssignProcessToJobObject(handle, GetCurrentProcess()), 0);
            job
        };
        let root = tempfile::tempdir()?;
        let store = root.path().join("store");
        private_fs::create_private_dir(&store)?;
        for name in ["credentials", "memory", "daily.log"] {
            let path = store.join(name);
            if name.ends_with(".log") {
                private_fs::append_private(&path)?.write_all(b"test")?;
            } else {
                private_fs::create_private(&path)?.write_all(b"test")?;
            }
            let opened = private_fs::open_private(&path)?;
            grant_everyone_read(&path, PROTECTED_DACL_SECURITY_INFORMATION);
            // The current user retains access. Only the additional principal
            // should prevent the store from accepting this file.
            assert_eq!(fs::read(&path)?, b"test");
            assert_eq!(
                private_fs::verify_private(&opened, true)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
            for result in [
                private_fs::open_private(&path),
                private_fs::append_private(&path),
            ] {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            }
        }
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            assert_ne!(
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut accounting).cast(),
                    size_of_val(&accounting) as u32,
                    null_mut()
                ),
                0
            );
        }
        assert_eq!(
            accounting.TotalProcesses, 1,
            "private_fs spawned a child process"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires NTFS with Developer Mode or permission to create symlinks"]
    fn file_reparse_point_never_opens_or_appends_to_private_target() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("credentials");
        private_fs::create_private(&path)?.write_all(b"original")?;
        let link = root.path().join("daily.log");
        symlink_file(&path, &link)?;
        // Also exercise the handle check independently of the path check.
        let reparse = fs::File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&link)?;
        assert_eq!(
            private_fs::verify_private(&reparse, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        for result in [
            private_fs::open_private(&link),
            private_fs::append_private(&link),
            private_fs::open_private_upgrading(&link),
            private_fs::append_private_upgrading(&link),
        ] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        assert_eq!(fs::read(path)?, b"original");
        Ok(())
    }
}

#[cfg(windows)]
mod job_runtime {
    use super::{HelperKind, helper_process};
    use std::{
        io::{self, Read, Write},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{Command, Stdio},
        ptr::null_mut,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            JobObjects::{
                IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                QueryInformationJobObject,
            },
            Threading::{
                GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
        },
    };

    const TEST: &str = "job_runtime::suspended_job_reaps_leader_and_stdout_holding_descendant";
    const LEADER: &str = "flydive-w39-job-leader";
    const LEAF: &str = "flydive-w39-job-leaf";

    fn fixture_command(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        // Extra positional filters identify the fixture in the standard Rust
        // test harness. The exact test name selects this function in children.
        command.args(["--exact", TEST, "--ignored", "--nocapture", role]);
        command
    }

    fn current_job_has_kill_on_close() {
        let mut member = 0;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            assert_ne!(
                IsProcessInJob(GetCurrentProcess(), null_mut(), &mut member),
                0
            );
            assert_ne!(member, 0, "helper ran without a job");
            assert_ne!(
                QueryInformationJobObject(
                    null_mut(),
                    JobObjectExtendedLimitInformation,
                    (&raw mut limits).cast(),
                    size_of_val(&limits) as u32,
                    null_mut()
                ),
                0
            );
        }
        assert_ne!(
            limits.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            0
        );
    }

    // A leader creates a bounded-lifetime descendant immediately on entry.
    // Both inherit the redirected stdout; the descendant deliberately keeps
    // it open after the leader exits. Reaping uses retained process handles.
    #[test]
    #[ignore = "requires native Windows Job Objects, no interactive desktop needed"]
    fn suspended_job_reaps_leader_and_stdout_holding_descendant() {
        if std::env::args().any(|arg| arg == LEAF) {
            current_job_has_kill_on_close();
            std::thread::sleep(Duration::from_secs(15));
            return;
        }
        if std::env::args().any(|arg| arg == LEADER) {
            current_job_has_kill_on_close();
            // Intentionally leave the descendant running for the parent job
            // to reap. This fixture never starts an external application.
            #[allow(clippy::zombie_processes)]
            let child = fixture_command(LEAF).stdin(Stdio::null()).spawn().unwrap();
            println!("W39_JOB_PIDS {} {}", std::process::id(), child.id());
            io::stdout().flush().unwrap();
            let _ = io::stdin().read_line(&mut String::new()).unwrap();
            return;
        }
        let open = |pid| {
            let raw = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            assert!(!raw.is_null(), "cannot retain process {pid}");
            unsafe { OwnedHandle::from_raw_handle(raw) }
        };
        for clean_exit in [true, false] {
            let (child_in, mut input) = io::pipe().unwrap();
            let (mut output, child_out) = io::pipe().unwrap();
            let mut command = fixture_command(LEADER);
            command.env_clear();
            if let Some(root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", root);
            }
            let process =
                helper_process::spawn(command, HelperKind::PolicyEvaluator, child_in, child_out)
                    .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut bytes = Vec::new();
            let handles = loop {
                let available =
                    helper_process::available(&output, process.exited().unwrap()).unwrap();
                if available != 0 {
                    let mut buffer = [0; 4096];
                    let count = available.min(buffer.len());
                    let read = output.read(&mut buffer[..count]).unwrap();
                    bytes.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some((_, rest)) = text.split_once("W39_JOB_PIDS ")
                        && let Some((line, _)) = rest.split_once('\n')
                    {
                        let pids = line
                            .split_whitespace()
                            .map(|pid| pid.parse::<u32>().unwrap())
                            .collect::<Vec<_>>();
                        assert_eq!(pids.len(), 2);
                        break [open(pids[0]), open(pids[1])];
                    }
                }
                assert!(
                    !process.exited().unwrap(),
                    "helper exited: {}",
                    String::from_utf8_lossy(&bytes)
                );
                assert!(
                    Instant::now() < deadline,
                    "helper never reported job membership"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            for handle in &handles {
                let mut member = 0;
                unsafe {
                    assert_ne!(
                        IsProcessInJob(handle.as_raw_handle(), null_mut(), &mut member),
                        0
                    );
                    assert_ne!(member, 0);
                    assert_eq!(WaitForSingleObject(handle.as_raw_handle(), 0), WAIT_TIMEOUT);
                }
            }
            if clean_exit {
                input.write_all(b"exit\n").unwrap();
                assert_eq!(
                    unsafe { WaitForSingleObject(handles[0].as_raw_handle(), 1000) },
                    WAIT_OBJECT_0
                );
                assert!(process.exited().unwrap());
                assert_eq!(
                    unsafe { WaitForSingleObject(handles[1].as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
            }
            // Keep the input and output handles live. In the other branch the
            // leader is hung in its read and needs forced job termination.
            drop(process);
            for handle in &handles {
                assert_eq!(
                    unsafe { WaitForSingleObject(handle.as_raw_handle(), 1000) },
                    WAIT_OBJECT_0,
                    "job member survived teardown"
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn stalled_semantic_snapshot_has_independent_entry_capacity_and_restart_backoff() {
    use desktop::{
        EntryEvidence, EntryReason, EntrySource, EntryState, SemanticSnapshot, WindowIdentity,
        semantic::{SemanticCoordinator, SemanticProvider, SnapshotLimits},
    };
    use flydive::subprocess::STATELESS_TIMEOUT;
    use futures::{future::BoxFuture, poll};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use surface::SurfaceBindingRef;
    use tokio::time::{Instant, advance};

    #[derive(Default)]
    struct Stalled(AtomicUsize);
    impl SemanticProvider for Stalled {
        fn snapshot<'a>(
            &'a self,
            _: SurfaceBindingRef,
            _: u64,
            _: &'a [String],
            _: SnapshotLimits,
        ) -> BoxFuture<'a, Result<SemanticSnapshot, DesktopError>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::pending())
        }
        fn focused_entry(&self) -> BoxFuture<'_, Result<EntryEvidence, DesktopError>> {
            Box::pin(std::future::ready(Ok(EntryEvidence {
                window: Some(WindowIdentity {
                    id: "0x1234".into(),
                    app: Some("fixture.exe".into()),
                    process_id: Some(7),
                    lifetime: None,
                }),
                sample: control::EntryEvidenceRef {
                    source: EntrySource::Uia,
                    sampled_mono_us: 17,
                    state: EntryState::Protected,
                    reason: None,
                },
            })))
        }
    }

    let provider = Arc::new(Stalled::default());
    let coordinator = SemanticCoordinator::new(provider.clone());
    let binding = SurfaceBindingRef {
        surface_id: 1,
        binding_generation: 3,
    };
    let limits = SnapshotLimits {
        nodes: 8,
        depth: 3,
        string_bytes: 128,
        timeout: STATELESS_TIMEOUT,
    };
    let mut snapshot = coordinator.snapshot(binding, 9, &[], limits);
    assert!(poll!(&mut snapshot).is_pending());
    let start = Instant::now();
    let entry = coordinator.focused_entry().await.unwrap();
    assert_eq!(entry.sample.state, EntryState::Protected);
    assert_eq!(entry.sample.reason, None::<EntryReason>);
    assert_eq!(Instant::now(), start);
    assert!(coordinator.snapshot(binding, 9, &[], limits).await.is_err());
    advance(STATELESS_TIMEOUT).await;
    assert!(snapshot.await.is_err());
    assert!(coordinator.snapshot(binding, 9, &[], limits).await.is_err());
    assert_eq!(provider.0.load(Ordering::Relaxed), 1);
    assert_eq!(
        coordinator.focused_entry().await.unwrap().sample.state,
        EntryState::Protected
    );
    advance(STATELESS_TIMEOUT).await;
    let mut restarted = coordinator.snapshot(binding, 9, &[], limits);
    assert!(poll!(&mut restarted).is_pending());
    assert_eq!(provider.0.load(Ordering::Relaxed), 2);
    drop(restarted);
    assert_eq!(
        flydive::subprocess::TEARDOWN_GRACE,
        Duration::from_millis(100)
    );
}

#[cfg(windows)]
mod native_contract {
    use super::{rect, relinquishment, support};
    use flydive::{
        control::DispatchDisposition,
        desktop::{
            AppCoverage, CaptureRequest, CheckResult, DesktopBackend, DesktopError,
            InterventionSource, MonitorInfo, Observation, Rect, SemanticSnapshot, Win32Desktop,
            WindowGeometry,
        },
        subprocess::{HelperConfig, HelperKind, OsSupervisor, Supervisor},
    };
    use futures::FutureExt;
    use serde_json::{Value, json};
    use std::{
        ptr::{null, null_mut},
        sync::{Arc, OnceLock, mpsc},
        thread::JoinHandle,
        time::Duration,
    };
    use tokio::time::{sleep, timeout};
    use tokio_util::sync::CancellationToken;
    use windows_sys::{
        Win32::{
            Foundation::{HWND, RECT},
            Graphics::{
                Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute},
                Gdi::COLOR_WINDOW,
            },
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                Input::KeyboardAndMouse::*,
                WindowsAndMessaging::*,
            },
        },
        core::w,
    };

    const CLASS: &str = "FlyDive.W3.9.Fixture";
    const SECRET: &str = "W39-test-password-value";

    enum WindowCommand {
        Activate,
        Close,
    }

    // The fixture owns a regular top-level HWND and optional native EDIT on
    // a message-pumping thread so cross-process UIA queries can complete.
    struct Window {
        raw: usize,
        edit: usize,
        commands: mpsc::Sender<WindowCommand>,
        thread: Option<JoinHandle<()>>,
    }

    impl Window {
        fn new(bounds: Rect, title: &str, password: Option<bool>) -> Self {
            Self::create(bounds, title, password, 0, WS_OVERLAPPEDWINDOW)
        }

        fn create(
            bounds: Rect,
            title: &str,
            password: Option<bool>,
            extended: u32,
            style: u32,
        ) -> Self {
            let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let (ready, created) = mpsc::sync_channel(1);
            let (commands, receiver) = mpsc::channel();
            let thread = std::thread::spawn(move || unsafe {
                assert!(
                    !SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                        .is_null()
                );
                let instance = GetModuleHandleW(null());
                static REGISTERED: OnceLock<()> = OnceLock::new();
                REGISTERED.get_or_init(|| {
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(DefWindowProcW),
                        hInstance: instance,
                        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                        hbrBackground: (COLOR_WINDOW as usize + 1) as _,
                        lpszClassName: w!("FlyDive.W3.9.Fixture"),
                        ..Default::default()
                    };
                    assert_ne!(RegisterClassW(&class), 0);
                });
                let hwnd = CreateWindowExW(
                    extended,
                    w!("FlyDive.W3.9.Fixture"),
                    title.as_ptr(),
                    style,
                    bounds.x,
                    bounds.y,
                    bounds.width as i32,
                    bounds.height as i32,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                );
                assert!(
                    !hwnd.is_null(),
                    "CreateWindowExW: {}",
                    std::io::Error::last_os_error()
                );
                let edit = password.map_or(null_mut(), |password| {
                    let text: Vec<u16> = SECRET.encode_utf16().chain([0]).collect();
                    let flags = WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | WS_BORDER
                        | (ES_AUTOHSCROLL | if password { ES_PASSWORD } else { 0 }) as u32;
                    let edit = CreateWindowExW(
                        0,
                        w!("EDIT"),
                        text.as_ptr(),
                        flags,
                        20,
                        30,
                        200,
                        28,
                        hwnd,
                        null_mut(),
                        instance,
                        null(),
                    );
                    assert!(!edit.is_null());
                    edit
                });
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                ready.send((hwnd as usize, edit as usize)).unwrap();
                let mut msg = MSG::default();
                loop {
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    match receiver.recv_timeout(Duration::from_millis(3)) {
                        Ok(WindowCommand::Activate) => {
                            SetForegroundWindow(hwnd);
                            if !edit.is_null() {
                                SetFocus(edit);
                            }
                        }
                        Ok(WindowCommand::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                DestroyWindow(hwnd);
            });
            let (raw, edit) = created.recv_timeout(Duration::from_secs(5)).unwrap();
            Self {
                raw,
                edit,
                commands,
                thread: Some(thread),
            }
        }

        fn hwnd(&self) -> HWND {
            self.raw as HWND
        }

        fn id(&self) -> String {
            format!("{:p}", self.hwnd())
        }

        async fn activate(&self) {
            self.commands.send(WindowCommand::Activate).unwrap();
            eprintln!(
                "If Windows denies programmatic activation, click the W3.9 fixture {:?}{}",
                self.id(),
                if self.edit != 0 {
                    " and its edit field"
                } else {
                    ""
                }
            );
            timeout(Duration::from_secs(10), async {
                loop {
                    let active = unsafe { GetForegroundWindow() } == self.hwnd();
                    let mut gui = GUITHREADINFO {
                        cbSize: size_of::<GUITHREADINFO>() as u32,
                        ..Default::default()
                    };
                    let focused = self.edit == 0
                        || (unsafe { GetGUIThreadInfo(0, &mut gui) } != 0
                            && gui.hwndFocus as usize == self.edit);
                    if active && focused {
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("fixture needs actual foreground and keyboard focus");
        }

        fn geometry(&self) -> WindowGeometry {
            let (mut outer, mut visible) = (RECT::default(), RECT::default());
            let (ok, hr) = unsafe {
                assert_eq!(DwmFlush(), 0);
                let previous =
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                assert!(!previous.is_null());
                let ok = GetWindowRect(self.hwnd(), &mut outer);
                let hr = DwmGetWindowAttribute(
                    self.hwnd(),
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&raw mut visible).cast(),
                    size_of::<RECT>() as u32,
                );
                SetThreadDpiAwarenessContext(previous);
                (ok, hr)
            };
            assert_ne!(ok, 0);
            assert_eq!(hr, 0, "DWM visible frame bounds unavailable");
            let convert = |r: RECT| {
                assert!(r.left < r.right && r.top < r.bottom);
                rect(
                    r.left,
                    r.top,
                    r.right.abs_diff(r.left),
                    r.bottom.abs_diff(r.top),
                )
            };
            WindowGeometry {
                outer_bounds: convert(outer),
                visible_frame_bounds: Some(convert(visible)),
            }
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let _ = self.commands.send(WindowCommand::Close);
            self.thread.take().unwrap().join().unwrap();
        }
    }

    // #255. This canvas and the MSAA annotations exist only in the test
    // process. Delivery to an accessibility client does not measure speech.
    mod msaa {
        use super::*;
        use std::{cell::Cell, time::Instant};
        use windows::{
            Win32::{
                Foundation::HWND as WindowHandle,
                System::{
                    Com::{
                        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
                        CoInitializeEx, CoUninitialize,
                    },
                    Variant::VARIANT,
                },
                UI::Accessibility::{
                    AccessibleObjectFromEvent, CAccPropServices, HWINEVENTHOOK, IAccPropServices,
                    NotifyWinEvent, PROPID_ACC_NAME, SetWinEventHook, UnhookWinEvent,
                },
            },
            core::PCWSTR,
        };

        thread_local! {
            static TARGET: Cell<usize> = const { Cell::new(0) };
            static READBACK: Cell<Option<windows::core::Result<String>>> = const { Cell::new(None) };
        }

        unsafe extern "system" fn receive(
            _: HWINEVENTHOOK,
            event: u32,
            hwnd: WindowHandle,
            object: i32,
            child: i32,
            _: u32,
            _: u32,
        ) {
            if event != EVENT_OBJECT_LIVEREGIONCHANGED
                || hwnd.0 as usize != TARGET.get()
                || object != OBJID_CLIENT
                || child != CHILDID_SELF as i32
            {
                return;
            }
            // Never unwind across the WinEvent callback. Use the child variant
            // returned by MSAA, which may designate the object itself.
            let mut accessible = None;
            let mut id = VARIANT::default();
            let name = unsafe {
                AccessibleObjectFromEvent(
                    hwnd,
                    object as u32,
                    child as u32,
                    &mut accessible,
                    &mut id,
                )
                .and_then(|()| accessible.ok_or_else(windows::core::Error::empty))
                .and_then(|acc| acc.get_accName(&id))
                .map(|text| text.to_string())
            };
            READBACK.set(Some(name));
        }

        fn responsive(hwnd: HWND, foreground: HWND) {
            // The canvas thread must still dispatch synchronous messages.
            let start = Instant::now();
            unsafe {
                assert_eq!(GetForegroundWindow(), foreground);
                assert_ne!(
                    SendMessageTimeoutW(
                        hwnd,
                        WM_NULL,
                        0,
                        0,
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        500,
                        null_mut()
                    ),
                    0
                );
            }
            assert!(start.elapsed() < Duration::from_secs(1));
        }

        fn probe() {
            let foreground = unsafe { GetForegroundWindow() };
            assert!(
                !foreground.is_null(),
                "an interactive foreground HWND is required"
            );
            let styles = WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT;
            let canvas = Window::create(rect(30, 30, 240, 44), "", None, styles, WS_POPUP);
            let actual = unsafe { GetWindowLongPtrW(canvas.hwnd(), GWL_EXSTYLE) } as u32;
            assert_eq!(actual & styles, styles);
            assert_ne!(unsafe { IsWindowVisible(canvas.hwnd()) }, 0);
            responsive(canvas.hwnd(), foreground);
            let hwnd = WindowHandle(canvas.hwnd());
            TARGET.set(canvas.raw);
            // The test thread is the out-of-context client. The independent
            // window thread keeps pumping while MSAA handles WM_GETOBJECT.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
            struct Apartment;
            impl Drop for Apartment {
                fn drop(&mut self) {
                    unsafe { CoUninitialize() };
                }
            }
            let _apartment = Apartment;
            let props: IAccPropServices =
                unsafe { CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER).unwrap() };
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_LIVEREGIONCHANGED,
                    EVENT_OBJECT_LIVEREGIONCHANGED,
                    None,
                    Some(receive),
                    std::process::id(),
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            assert!(!hook.is_invalid(), "SetWinEventHook failed");
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for text in ["Проверка аннотации", "Annotation check"] {
                    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
                    READBACK.set(None);
                    let start = Instant::now();
                    unsafe {
                        props
                            .SetHwndPropStr(
                                hwnd,
                                OBJID_CLIENT as u32,
                                CHILDID_SELF,
                                PROPID_ACC_NAME,
                                PCWSTR(wide.as_ptr()),
                            )
                            .unwrap();
                        NotifyWinEvent(
                            EVENT_OBJECT_LIVEREGIONCHANGED,
                            hwnd,
                            OBJID_CLIENT,
                            CHILDID_SELF as i32,
                        );
                    }
                    let mut msg = MSG::default();
                    loop {
                        assert!(
                            start.elapsed() < Duration::from_secs(2),
                            "WinEvent timeout for {text}"
                        );
                        responsive(canvas.hwnd(), foreground);
                        if let Some(name) = READBACK.take() {
                            assert_eq!(name.unwrap(), text);
                            break;
                        }
                        unsafe {
                            if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                                TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            } else {
                                MsgWaitForMultipleObjectsEx(
                                    0,
                                    null(),
                                    10,
                                    QS_ALLINPUT,
                                    MWMO_INPUTAVAILABLE,
                                );
                            }
                        }
                    }
                    eprintln!("MSAA name {text:?} delivered in {:?}", start.elapsed());
                }
            }));
            unsafe {
                let unhooked = UnhookWinEvent(hook);
                props
                    .ClearHwndProps(hwnd, OBJID_CLIENT as u32, CHILDID_SELF, &[PROPID_ACC_NAME])
                    .unwrap();
                assert!(unhooked.as_bool());
            }
            responsive(canvas.hwnd(), foreground);
            drop(canvas);
            assert_eq!(unsafe { GetForegroundWindow() }, foreground);
            if let Err(error) = result {
                std::panic::resume_unwind(error);
            }
        }

        #[test]
        #[ignore = "requires an isolated interactive Windows desktop with MSAA"]
        fn live_region_reads_both_names_without_activation() {
            const TEST: &str =
                "native_contract::msaa::live_region_reads_both_names_without_activation";
            if std::env::var("FLYDIVE_WIN32_PROBE").as_deref() == Ok(TEST) {
                probe();
                return;
            }
            let passed = crate::isolated_probe(TEST);
            eprintln!(
                "LIVE_REGION_DELIVERY={}",
                if passed { "PASS" } else { "FAIL" }
            );
            eprintln!("NVDA_SPEECH=GATED");
            assert!(passed);
        }
    }

    fn own_exe() -> String {
        std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    async fn primary(desktop: &Win32Desktop) -> (Observation, MonitorInfo) {
        let observation = desktop
            .observe(CaptureRequest {
                max_size: Some((160, 120)),
                ..Default::default()
            })
            .await
            .unwrap();
        let monitor = observation
            .monitors
            .iter()
            .find(|m| m.primary)
            .unwrap()
            .clone();
        assert!(
            monitor.bounds.width >= 800 && monitor.bounds.height >= 600,
            "fixture needs an 800x600 or larger desktop"
        );
        (observation, monitor)
    }

    fn fixture_bounds(monitor: &MonitorInfo) -> Rect {
        rect(monitor.bounds.x + 200, monitor.bounds.y + 150, 320, 220)
    }

    mod injected {
        use super::*;
        use flydive::desktop::{InputEvent, InputKind, InputSource, win32_plan};
        use futures::{StreamExt, stream::BoxStream};
        use windows_sys::Win32::{
            Foundation::POINT,
            UI::{
                HiDpi::DPI_AWARENESS_CONTEXT,
                Input::KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
                    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_MOVE, MOUSEEVENTF_MOVE_NOCOALESCE,
                    MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
                },
            },
        };

        const OWN: usize = 0x4444_5645;
        const GUEST: usize = 0;
        type Events = BoxStream<'static, Result<InputEvent, DesktopError>>;

        struct Cursor(POINT, DPI_AWARENESS_CONTEXT);
        impl Cursor {
            fn center(bounds: Rect) -> Self {
                let mut old = POINT::default();
                unsafe {
                    assert_ne!(GetPhysicalCursorPos(&mut old), 0);
                    let previous =
                        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    assert!(!previous.is_null());
                    let cursor = Self(old, previous);
                    assert_ne!(SetPhysicalCursorPos(bounds.x + 120, bounds.y + 110), 0);
                    cursor
                }
            }
        }
        impl Drop for Cursor {
            fn drop(&mut self) {
                unsafe {
                    SetPhysicalCursorPos(self.0.x, self.0.y);
                    SetThreadDpiAwarenessContext(self.1);
                }
            }
        }

        fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS, marker: usize) -> INPUT {
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: data as u32,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: marker,
                    },
                },
            }
        }

        fn send(batch: &[INPUT]) {
            let sent = unsafe {
                SendInput(
                    batch.len() as u32,
                    batch.as_ptr(),
                    size_of::<INPUT>() as i32,
                )
            };
            assert_eq!(
                sent as usize,
                batch.len(),
                "SendInput: {}",
                std::io::Error::last_os_error()
            );
        }

        async fn sample(events: &mut Events) -> InputEvent {
            timeout(Duration::from_secs(2), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        }

        #[tokio::test]
        #[ignore = "requires isolated interactive Windows with low-level mouse hooks"]
        async fn sub_120_wheel_deltas_through_sendinput_and_low_level_hook() {
            let desktop = Win32Desktop::new().unwrap();
            let (_, monitor) = primary(&desktop).await;
            let bounds = fixture_bounds(&monitor);
            let window = Window::new(bounds, "Wheel fixture", None);
            window.activate().await;
            let _cursor = Cursor::center(bounds);
            let mut events = desktop.events();
            for axis in [MOUSEEVENTF_WHEEL, MOUSEEVENTF_HWHEEL] {
                for (raw, delta) in crate::wheel_cases() {
                    send(&[mouse(0, 0, raw, axis, GUEST)]);
                    let event = sample(&mut events).await;
                    assert_eq!(
                        event.kind,
                        InputKind::Scroll { delta },
                        "axis={axis} raw={raw}"
                    );
                    assert_eq!(event.source, InputSource::ExternalInjected);
                    assert!(!event.source.may_interrupt(false));
                    assert!(event.source.may_interrupt(true));
                }
            }
        }

        #[tokio::test]
        #[ignore = "requires isolated interactive Windows with low-level mouse hooks"]
        async fn guest_sendinput_burst_isolated_from_own_motion_and_slow_takeover() {
            let desktop = Win32Desktop::new().unwrap();
            let (_, monitor) = primary(&desktop).await;
            let bounds = fixture_bounds(&monitor);
            let window = Window::new(bounds, "Motion fixture", None);
            window.activate().await;
            let _cursor = Cursor::center(bounds);
            let mut events = desktop.events();
            // Primary monitor absolute points avoid pointer acceleration. Batch
            // below the hook queue size so a stalled consumer isn't simulated.
            let mut x = bounds.x + 120;
            let mut movement = |step, marker| {
                x += step;
                mouse(
                    win32_plan::absolute(x, 0, monitor.bounds.width).unwrap(),
                    win32_plan::absolute(bounds.y + 110, 0, monitor.bounds.height).unwrap(),
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE_NOCOALESCE,
                    marker,
                )
            };
            let start = std::time::Instant::now();
            let io = Arc::new(support::Harness::default());
            let owner = io.start().await;
            owner.command("watch".into()).await.unwrap();
            for _ in 0..10 {
                let batch: Vec<_> = (0..50)
                    .flat_map(|_| [movement(1, GUEST), movement(-1, OWN)])
                    .collect();
                send(&batch);
                for i in 0..batch.len() {
                    let event = sample(&mut events).await;
                    let (source, dx) = if i % 2 == 0 {
                        (InputSource::ExternalInjected, 1.)
                    } else {
                        (InputSource::Synthetic, -1.)
                    };
                    assert_eq!(event.source, source);
                    assert_eq!(event.kind, InputKind::Motion { dx, dy: 0. });
                    assert!(!source.may_interrupt(false));
                    assert_eq!(
                        source.may_interrupt(true),
                        source == InputSource::ExternalInjected
                    );
                    io.input.push(event);
                }
                assert_eq!(
                    owner.status().await.unwrap().state,
                    flydive::control::SessionState::Running
                );
            }
            owner.stop().await.unwrap();
            eprintln!(
                "1000 interleaved SendInput reports in {:?}",
                start.elapsed()
            );
            let mut samples = Vec::new();
            for step in crate::SLOW_STEPS {
                send(&[movement(step, GUEST)]);
                samples.push(sample(&mut events).await);
            }
            crate::check_slow_motion(&samples, InputSource::ExternalInjected).await;
            assert!(desktop.held_inputs().unwrap().clear());
        }
    }

    fn request(monitor: &MonitorInfo) -> CaptureRequest {
        CaptureRequest {
            monitor_id: Some(monitor.id.clone()),
            max_size: Some((160, 120)),
        }
    }

    fn excluded(result: Result<Observation, DesktopError>) {
        assert!(
            matches!(result, Err(DesktopError::Unavailable(reason)) if reason.contains("App exclusion coverage"))
        );
    }

    #[tokio::test]
    #[ignore = "requires an isolated interactive Windows desktop with DWM"]
    async fn untitled_window_outside_roi_rejects_full_source_and_passive_capture() {
        let desktop = Arc::new(Win32Desktop::new().unwrap());
        let (before, primary) = primary(&desktop).await;
        let window = Window::new(fixture_bounds(&primary), "", None);
        assert_eq!(unsafe { GetWindowTextLengthW(window.hwnd()) }, 0);
        assert_ne!(unsafe { IsWindowVisible(window.hwnd()) }, 0);
        assert!(
            !desktop
                .list_windows()
                .await
                .unwrap()
                .unwrap()
                .iter()
                .any(|w| w.id == window.id())
        );
        let apps = vec![own_exe()];
        let source = primary.bounds;
        let roi = rect(source.x + 10, source.y + 10, 40, 40);
        assert!(!window.geometry().outer_bounds.contains(roi.x, roi.y));
        assert_eq!(desktop.app_coverage(source, &[]), AppCoverage::Covered);
        assert_eq!(desktop.app_coverage(source, &apps), AppCoverage::Excluded);
        assert_eq!(
            desktop.app_coverage(source, &[CLASS.into()]),
            AppCoverage::Excluded
        );
        let mut config = support::config();
        config.privacy.excluded_apps = apps;
        let control = relinquishment::controller(desktop.clone(), config).await;
        assert!(control.observe_roi(request(&primary), roi).await.is_err());
        excluded(desktop.observe(request(&primary)).await);
        excluded(desktop.observe_passive(request(&primary)).await);
        drop(window);
        let next = control.observe(request(&primary)).await.unwrap();
        assert_eq!(next.observation_id, before.observation_id + 1);
        control.stop().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires two disjoint Windows displays and an isolated interactive desktop"]
    async fn excluded_foreground_on_other_display_omits_metadata_from_clear_capture() {
        let desktop = Win32Desktop::new().unwrap();
        let (before, primary) = primary(&desktop).await;
        let other = before
            .monitors
            .iter()
            .find(|m| m.id != primary.id)
            .expect("second display required");
        let private = Window::new(fixture_bounds(&primary), "W3.9 private fixture", None);
        private.activate().await;
        let apps = vec![own_exe()];
        desktop.configure_exclusions(&apps).unwrap();
        assert_eq!(
            desktop.app_coverage(primary.bounds, &apps),
            AppCoverage::Excluded
        );
        assert_eq!(
            desktop.app_coverage(other.bounds, &apps),
            AppCoverage::Covered
        );
        let frame = desktop.observe(request(other)).await.unwrap();
        assert_eq!(frame.bounds, other.bounds);
        assert!(frame.active_window.is_none());
        assert!(desktop.window_identity(&frame).is_none());
        assert!(desktop.window_geometry(frame.observation_id).is_none());
        let passive = desktop.observe_passive(request(other)).await.unwrap();
        assert_eq!(passive.observation_id, 0);
        assert!(passive.active_window.is_none());
        assert!(
            !desktop
                .list_windows()
                .await
                .unwrap()
                .unwrap()
                .iter()
                .any(|w| w.id == private.id())
        );
    }

    #[tokio::test]
    #[ignore = "requires an isolated interactive Windows desktop with DWM resize borders"]
    async fn exact_hwnd_foreground_and_dwm_visible_bounds_keep_capture_geometry_independent() {
        let desktop = Win32Desktop::new().unwrap();
        let (_, primary) = primary(&desktop).await;
        let first = Window::new(fixture_bounds(&primary), "W3.9 same title", None);
        let second_bounds = rect(primary.bounds.x + 380, primary.bounds.y + 240, 320, 220);
        let second = Window::new(second_bounds, "W3.9 same title", None);
        first.activate().await;
        let candidates = desktop.list_windows().await.unwrap().unwrap();
        for window in [&first, &second] {
            let candidate = candidates.iter().find(|c| c.id == window.id()).unwrap();
            assert_eq!(candidate.title, "W3.9 same title");
            assert!(
                candidate
                    .app
                    .as_deref()
                    .is_some_and(|app| app.eq_ignore_ascii_case(&own_exe()))
            );
            assert_eq!(candidate.class.as_deref(), Some(CLASS));
        }
        assert_ne!(first.id(), second.id());
        assert!(desktop.focus_window_by_id(&second.id()).await.unwrap());
        assert_eq!(unsafe { GetForegroundWindow() }, second.hwnd());
        let expected = second.geometry();
        assert_ne!(
            expected.visible_frame_bounds,
            Some(expected.outer_bounds),
            "DWM invisible resize border required"
        );
        let frame = desktop.observe(request(&primary)).await.unwrap();
        let window = frame.active_window.as_ref().unwrap();
        assert_eq!(window.id, second.id());
        assert_eq!(window.bounds, Some(expected.outer_bounds));
        assert_eq!(
            desktop.window_geometry(frame.observation_id),
            Some(expected)
        );
        let identity = desktop.window_identity(&frame).unwrap();
        assert_eq!(identity.id, second.id());
        assert_eq!(identity.process_id, Some(std::process::id()));
        assert!(identity.lifetime.is_some());
        assert_eq!(frame.bounds, primary.bounds);
        assert_ne!(frame.bounds, expected.outer_bounds);
        let visible = expected.visible_frame_bounds.unwrap();
        let anchor = (visible.x + 80, visible.y + 90);
        let pin = relinquishment::pin(&desktop, &frame, Some(anchor));
        assert_eq!(desktop.preflight(&pin).await, CheckResult::Matched);
        assert!(desktop.focus_window_by_id(&first.id()).await.unwrap());
        assert_eq!(unsafe { GetForegroundWindow() }, first.hwnd());
        assert_eq!(desktop.preflight(&pin).await, CheckResult::Changed);
        let closed = second.id();
        drop(second);
        assert!(desktop.focus_window_by_id(&closed).await.is_err());
        assert!(matches!(
            desktop.focus_window_by_id("0x0").await,
            Err(DesktopError::InvalidInput(_))
        ));
    }

    async fn uia_query(kind: HelperKind, request: Value) -> Value {
        let mut config = HelperConfig::new(
            kind,
            env!("CARGO_BIN_EXE_flydive").into(),
            64 * 1024,
            2 * 1024 * 1024,
        );
        config.args.push("--flydive-uia-helper".into());
        assert_eq!(config.timeout, flydive::subprocess::STATELESS_TIMEOUT);
        // The protocol/property checks allow cold debug executable and COM
        // startup. The independent capacity test checks the production budget.
        config.timeout = Duration::from_secs(3);
        let helper = OsSupervisor
            .spawn(config, CancellationToken::new())
            .await
            .unwrap();
        helper
            .send(serde_json::to_vec(&request).unwrap())
            .await
            .unwrap();
        let bytes = helper.receive().await.unwrap();
        let (_, reply): (u64, Value) = serde_json::from_slice(&bytes).unwrap();
        reply
    }

    fn snapshot_request(apps: &[String]) -> Value {
        json!({"Snapshot": {
            "binding": flydive::surface::SurfaceBindingRef { surface_id: 1, binding_generation: 1 },
            "topology_revision": 7,
            "excluded_apps": apps,
            "limits": {"nodes": 64, "depth": 5, "string_bytes": 4096, "timeout": {"secs": 2, "nanos": 0}}
        }})
    }

    fn independent_uia_password(window: &Window, expected: bool) {
        use windows::Win32::{
            Foundation::HWND as ComHwnd,
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                    CoUninitialize,
                },
                Variant::VT_BOOL,
            },
            UI::Accessibility::{CUIAutomation, IUIAutomation, UIA_IsPasswordPropertyId},
        };
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() }
            }
        }
        let _apartment = Apartment;
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let sentinel = unsafe { uia.ReservedNotSupportedValue() }.unwrap();
        assert!(
            unsafe { uia.CheckNotSupported(&sentinel.into()) }
                .unwrap()
                .as_bool()
        );
        let element = unsafe { uia.ElementFromHandle(ComHwnd(window.edit as _)) }.unwrap();
        let value =
            unsafe { element.GetCurrentPropertyValueEx(UIA_IsPasswordPropertyId, true) }.unwrap();
        assert!(!unsafe { uia.CheckNotSupported(&value) }.unwrap().as_bool());
        assert_eq!(value.vt(), VT_BOOL);
        assert_eq!(bool::try_from(&value).unwrap(), expected);
    }

    #[tokio::test]
    #[ignore = "requires an isolated interactive Windows desktop with UI Automation"]
    async fn supervised_uia_helper_preserves_password_evidence_and_prunes_private_metadata() {
        let desktop = Win32Desktop::new().unwrap();
        let (_, primary) = primary(&desktop).await;
        for password in [false, true] {
            let window = Window::new(fixture_bounds(&primary), "W3.9 UIA fixture", Some(password));
            window.activate().await;
            independent_uia_password(&window, password);
            let reply = uia_query(HelperKind::SemanticEntry, json!("FocusedEntry")).await;
            assert_eq!(reply["Entry"]["window"]["id"], window.id());
            assert_eq!(reply["Entry"]["protected"], password);
            let response = uia_query(HelperKind::SemanticSnapshot, snapshot_request(&[])).await;
            assert!(!response.to_string().contains(SECRET));
            let sample: SemanticSnapshot =
                serde_json::from_value(response["Snapshot"].clone()).unwrap();
            assert_eq!(sample.window.id, window.id());
            assert!(sample.nodes.len() <= 64);
            assert!(sample.nodes.iter().all(|n| !n.protected
                || (n.name.is_none()
                    && !sample.nodes.iter().any(|child| child.parent == Some(n.id)))));
            if password {
                assert!(sample.truncated || sample.nodes.iter().any(|n| n.protected));
            }
            let excluded =
                uia_query(HelperKind::SemanticSnapshot, snapshot_request(&[own_exe()])).await;
            assert_eq!(excluded, json!({"Unavailable": "excluded"}));
        }
    }

    #[tokio::test]
    #[ignore = "requires an interactive Windows session with UI Automation"]
    async fn supervised_uia_helper_names_the_button_under_a_point_but_no_text_field() {
        for (class, text, expected) in [
            (w!("BUTTON"), "Xóa", json!({"Label": "Xóa"})),
            (w!("BUTTON"), "Gửi", json!({"Label": "Gửi"})),
            (w!("BUTTON"), "Delete", json!({"Label": "Delete"})),
            (w!("BUTTON"), "Mở", json!({"Label": "Mở"})),
            (w!("EDIT"), SECRET, json!({"Label": null})),
        ] {
            let class = class as usize;
            let (ready, center) = mpsc::sync_channel(1);
            let (close, closed) = mpsc::channel::<()>();
            let thread = std::thread::spawn(move || unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
                // Shown without activation, so it never takes the keyboard.
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class as *const u16,
                    text.as_ptr(),
                    WS_POPUP | WS_VISIBLE,
                    300,
                    300,
                    160,
                    60,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                assert!(!hwnd.is_null());
                let mut r = RECT::default();
                assert_ne!(GetWindowRect(hwnd, &mut r), 0);
                ready
                    .send(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
                    .unwrap();
                let mut msg = MSG::default();
                while closed.recv_timeout(Duration::from_millis(3))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                DestroyWindow(hwnd);
            });
            let (x, y) = center.recv_timeout(Duration::from_secs(5)).unwrap();
            let started = std::time::Instant::now();
            let reply = uia_query(HelperKind::SemanticEntry, json!({"LabelAt": [x, y]})).await;
            eprintln!("lookup took {:?}", started.elapsed());
            drop(close);
            thread.join().unwrap();
            assert_eq!(reply, expected, "{text}");
        }
    }

    /// No activation or input: the helper must use the point, even while a
    /// different window keeps keyboard focus. All controls belong to this test.
    #[tokio::test]
    #[ignore = "shows a non-activating test dialog on an interactive Windows desktop"]
    async fn supervised_uia_reads_an_unfocused_dialog_at_the_button() {
        use windows_sys::Win32::Foundation::POINT;
        let (ready, center) = mpsc::sync_channel(1);
        let (close, closed) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let dialog = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("#32770"),
                w!("FlyDive UIA test"),
                WS_POPUP | WS_CAPTION,
                100,
                100,
                360,
                165,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!dialog.is_null(), "{}", std::io::Error::last_os_error());
            let child = |class, name, y| {
                CreateWindowExW(
                    0,
                    class,
                    name,
                    WS_VISIBLE | WS_CHILD,
                    15,
                    y,
                    300,
                    28,
                    dialog,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                )
            };
            assert!(!child(w!("STATIC"), w!("Ghi đè tệp thử nghiệm?"), 10).is_null());
            let button = child(w!("BUTTON"), w!("Có"), 48);
            assert!(!button.is_null());
            ShowWindow(dialog, SW_SHOWNOACTIVATE);
            let mut r = RECT::default();
            assert_ne!(GetWindowRect(button, &mut r), 0);
            let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            assert_ne!(GetForegroundWindow(), dialog);
            assert_eq!(WindowFromPoint(POINT { x, y }), button);
            ready.send((x, y)).unwrap();
            let mut msg = MSG::default();
            while closed.recv_timeout(Duration::from_millis(3))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            DestroyWindow(dialog);
        });
        let (x, y) = center.recv_timeout(Duration::from_secs(5)).unwrap();
        let reply = uia_query(HelperKind::SemanticEntry, json!({"DialogAt": [x, y]})).await;
        // The button and text are in the same window. Their appearance
        // cannot establish which one accepts a press.
        let live = uia_query(HelperKind::SemanticEntry, json!({"DocumentControl": [x,y]})).await;
        let caption = uia_query(HelperKind::SemanticEntry, json!({"DocumentControl": [x,y-38]})).await;
        drop(close);
        thread.join().unwrap();
        let dialog = &reply["Dialog"];
        assert!(
            dialog["text"]
                .as_str()
                .is_some_and(|text| text.contains("Ghi đè tệp thử nghiệm?"))
        );
        assert_eq!(live, json!({"DocumentControl":true}));
        assert_eq!(caption, json!({"DocumentControl":false}));
        assert_eq!(dialog["focus"], "Có");
        assert_eq!(dialog["field"], false);
    }

    #[tokio::test]
    #[ignore = "opens a message box on an interactive Windows desktop"]
    async fn supervised_uia_helper_reads_the_dialog_that_has_the_focus() {
        let text = "This will be permanently deleted. Continue?";
        let thread = std::thread::spawn(move || unsafe {
            let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
            let (text, title) = (wide(text), wide("FlyDive dialog fixture"));
            MessageBoxW(
                null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
            )
        });
        for _ in 0..50 {
            if foreground_title() == "FlyDive dialog fixture" {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        let front = foreground_title() == "FlyDive dialog fixture";
        let started = std::time::Instant::now();
        let reply = uia_query(HelperKind::SemanticEntry, json!("FocusedDialog")).await;
        eprintln!("lookup took {:?}", started.elapsed());
        unsafe {
            let title: Vec<u16> = "FlyDive dialog fixture\0".encode_utf16().collect();
            PostMessageW(
                FindWindowW(null(), title.as_ptr()),
                WM_COMMAND,
                IDNO as usize,
                0,
            );
        }
        assert_eq!(thread.join().unwrap(), IDNO);
        assert!(front, "the message box never came to the front");
        let dialog = &reply["Dialog"];
        assert!(dialog["text"].as_str().unwrap().contains(text), "{reply}");
        assert_eq!(dialog["focus"], "Yes", "{reply}");
        assert_eq!(dialog["field"], false, "{reply}");
    }

    struct Browser {
        process: std::process::Child,
        title: String,
        _profile: tempfile::TempDir,
    }

    impl Browser {
        /// A new process and profile, so that its accessibility tree is cold.
        async fn open(address: &str, title: &str) -> Self {
            let program = std::env::var("FLYDIVE_TEST_BROWSER")
                .unwrap_or(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into());
            let profile = tempfile::tempdir().unwrap();
            let process = std::process::Command::new(program)
                .arg(format!("--user-data-dir={}", profile.path().display()))
                .args(["--no-first-run", "--no-default-browser-check"])
                .args(["--start-maximized", address])
                .spawn()
                .unwrap();
            let mut browser = Self {
                process,
                title: String::new(),
                _profile: profile,
            };
            for _ in 0..300 {
                sleep(Duration::from_millis(100)).await;
                browser.title = foreground_title();
                if browser.title.contains(title) {
                    return browser;
                }
            }
            panic!("no page in front, but {:?}", browser.title);
        }
    }

    impl Drop for Browser {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    fn foreground_title() -> String {
        let mut title = [0u16; 256];
        let length = unsafe {
            GetWindowTextW(
                GetForegroundWindow(),
                title.as_mut_ptr(),
                title.len() as i32,
            )
        };
        String::from_utf16_lossy(&title[..length.max(0) as usize])
    }

    /// The first answer comes from a cold browser. A later one can only be
    /// better known, so wait for it to settle.
    async fn focus_kinds() -> (Value, Value) {
        let ask = || uia_query(HelperKind::SemanticEntry, json!("FocusKind"));
        let started = std::time::Instant::now();
        let first = ask().await;
        eprintln!("first {first} after {:?}", started.elapsed());
        let mut last = first.clone();
        for _ in 0..3 {
            sleep(Duration::from_millis(500)).await;
            let started = std::time::Instant::now();
            last = ask().await;
            eprintln!("then {last} after {:?}", started.elapsed());
        }
        (first, last)
    }

    #[tokio::test]
    #[ignore = "opens a browser on an interactive Windows desktop"]
    async fn enter_is_harmless_only_when_a_web_page_itself_has_the_focus() {
        let folder = tempfile::tempdir().unwrap();
        let focus = "<script>document.querySelector('#it').focus()</script>";
        let mut wrong = Vec::new();
        let modal = "position:fixed;left:30%;top:30%;width:40%;height:40%";
        for (name, body, harmless) in [
            ("nothing", "<p>Only text</p>", true),
            (
                "board",
                "<div id=it tabindex=0><canvas width=300 height=200></canvas><input></div>",
                true,
            ),
            (
                "board with a panel",
                "<div id=it tabindex=0 style='height:90vh'><div role=dialog style='width:40px'>Red</div></div>",
                true,
            ),
            (
                "board with a dialog",
                &format!(
                    "<div id=it tabindex=0 style='height:90vh'><div role=dialog style='{modal}'>Send?</div></div>"
                ),
                false,
            ),
            ("search", "<input id=it type=search>", false),
            ("password", "<input id=it type=password>", false),
            (
                "form",
                "<form><textarea id=it></textarea><button>OK</button></form>",
                false,
            ),
            ("chat", "<div id=it contenteditable>Hello</div>", false),
            ("empty chat", "<div id=it contenteditable></div>", false),
            (
                "plain chat",
                "<div id=it contenteditable=plaintext-only><p>Hello</p></div>",
                false,
            ),
            (
                "chat with a role",
                "<div id=it role=textbox tabindex=0>Hello</div>",
                false,
            ),
            (
                "page editor",
                "<script>document.designMode='on'</script><p>Hello</p>",
                false,
            ),
            (
                "editor in a frame",
                "<iframe id=it srcdoc='<body contenteditable>Hello</body>'></iframe>",
                false,
            ),
            (
                "field in a frame",
                "<iframe srcdoc='<input id=f><script>f.focus()</script>'></iframe>",
                false,
            ),
            ("button", "<button id=it>Send</button>", false),
            ("link", "<a id=it href=x>Send</a>", false),
            (
                "plain button",
                "<div id=it tabindex=0 onclick='send()'>Send</div>",
                false,
            ),
            ("remote screen", "<canvas id=it tabindex=0></canvas>", false),
            (
                "dialog",
                "<div role=dialog id=it tabindex=-1>Send it?<button>Yes</button></div>",
                false,
            ),
            (
                "area in a dialog",
                "<div role=dialog><div id=it tabindex=0>Send it?</div></div>",
                false,
            ),
            (
                "dialog without focus",
                "<div id=it tabindex=0>Page</div><div role=alertdialog>Send?</div>",
                false,
            ),
            (
                "modal without focus",
                "<dialog id=d>Send?</dialog><script>d.showModal();document.activeElement.blur()</script>",
                false,
            ),
        ] {
            eprintln!("== {name}");
            let title = format!("flydive {name}");
            let file = folder
                .path()
                .join(format!("{}.html", name.replace(' ', "-")));
            let script = if body.contains("id=it") { focus } else { "" };
            std::fs::write(
                &file,
                format!("<!doctype html><title>{title}</title><body>{body}{script}"),
            )
            .unwrap();
            let address = format!("file:///{}", file.display().to_string().replace('\\', "/"));
            let _browser = Browser::open(&address, &title).await;
            let (first, last) = focus_kinds().await;
            let page = json!({"Focus": "page"});
            if (last == page) != harmless || (first == page && !harmless) {
                wrong.push((name, first, last));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    #[ignore = "opens excalidraw.com in a browser on an interactive Windows desktop"]
    async fn enter_is_harmless_while_drawing_in_excalidraw() {
        let _browser = Browser::open("https://excalidraw.com", "Excalidraw").await;
        sleep(Duration::from_secs(5)).await;
        let page = json!({"Focus": "page"});
        assert_eq!(focus_kinds().await.1, page, "after loading");
        let press = |key: u16, up| unsafe {
            keybd_event(key as u8, 0, if up { KEYEVENTF_KEYUP } else { 0 }, 0)
        };
        let point = |x, y| async move {
            unsafe { SetCursorPos(x, y) };
            sleep(Duration::from_millis(100)).await;
            unsafe { mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0) };
            sleep(Duration::from_millis(50)).await;
            unsafe { mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0) };
            sleep(Duration::from_millis(400)).await;
        };
        let tap = |key: u16| async move {
            press(key, false);
            press(key, true);
            sleep(Duration::from_millis(300)).await;
        };
        // A line with several points stays open until Enter, as in a roof.
        tap(u16::from(b'L')).await;
        for (x, y) in [(500, 500), (600, 400), (700, 500)] {
            point(x, y).await;
        }
        assert_eq!(focus_kinds().await.1, page, "in the middle of a line");
        tap(VK_RETURN).await;
        assert_eq!(focus_kinds().await.1, page, "after the line");
        // Text on the board is a field, where Enter starts a new line.
        tap(u16::from(b'T')).await;
        point(500, 600).await;
        assert_eq!(
            focus_kinds().await.1,
            json!({"Focus": "field"}),
            "in a text"
        );
    }

    #[tokio::test]
    #[ignore = "requires interactive Windows UIA; class-only exclusion regression"]
    async fn uia_class_exclusion_matches_native_app_coverage() {
        let desktop = Win32Desktop::new().unwrap();
        let (_, primary) = primary(&desktop).await;
        let window = Window::new(
            fixture_bounds(&primary),
            "W3.9 class exclusion fixture",
            Some(false),
        );
        window.activate().await;
        let apps = [CLASS.into()];
        assert_eq!(
            desktop.app_coverage(primary.bounds, &apps),
            AppCoverage::Excluded
        );
        // Capture recognizes native window classes. The UIA path must reject
        // this same local fixture before reading its semantic metadata.
        let reply = uia_query(HelperKind::SemanticSnapshot, snapshot_request(&apps)).await;
        assert_eq!(reply, json!({"Unavailable": "excluded"}));
    }

    #[tokio::test]
    #[ignore = "requires isolated interactive Windows and an operator pressing Escape once when prompted"]
    async fn physical_escape_to_last_native_release_during_drag_modifier_and_wait() {
        let desktop = Arc::new(Win32Desktop::new().unwrap());
        let (_, primary) = primary(&desktop).await;
        let window = Window::new(
            fixture_bounds(&primary),
            "W3.9 release timing fixture",
            None,
        );
        window.activate().await;
        let capability = desktop
            .capabilities()
            .intervention
            .expect("live Win32 hooks required");
        assert_eq!(capability.source, InterventionSource::Win32LowLevelHook);
        assert_eq!(capability.relinquishment_bound, Duration::from_millis(100));
        assert!(desktop.supports_hold());
        let down = |key| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        assert!(!down(VK_SHIFT) && !down(VK_LBUTTON));
        let control = relinquishment::controller(desktop.clone(), support::config()).await;
        let frame = desktop.observe(request(&primary)).await.unwrap();
        assert_eq!(frame.active_window.as_ref().unwrap().id, window.id());
        let visible = window.geometry().visible_frame_bounds.unwrap();
        let mut events = desktop.events();
        let wait = relinquishment::start_wait(&control).await;
        // Always release through the backend after a failed measurement too.
        let result = std::panic::AssertUnwindSafe(async {
            relinquishment::hold_drag(
                &*desktop,
                &frame,
                (visible.x + 80, visible.y + 90),
                (visible.x + 100, visible.y + 100),
            )
            .await
            .unwrap();
            assert!(down(VK_SHIFT) && down(VK_LBUTTON));
            eprintln!("W3.9 READY: press physical Escape once now (within 3 seconds)");
            // Win32's hook decoder labels ordinary keys as "Key". Shift is
            // the only injected key in this test, with OS state readback.
            let (t0, t2) = timeout(
                Duration::from_secs(3),
                relinquishment::escape_to_last_up(&mut events, "Key"),
            )
            .await
            .expect("physical takeover / synthetic release not witnessed");
            eprintln!(
                "Win32LowLevelHook t0={t0:?} t2={t2:?} elapsed={:?} bound={:?}",
                t2 - t0,
                capability.relinquishment_bound
            );
            assert!(t2 - t0 <= capability.relinquishment_bound);
            assert!(
                timeout(Duration::from_secs(2), wait)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
            relinquishment::assert_paused(&control, &*desktop).await;
            assert!(!down(VK_SHIFT) && !down(VK_LBUTTON));
        })
        .catch_unwind()
        .await;
        let released = desktop.release_all_inputs().await;
        let stopped = control.stop().await;
        released.unwrap();
        stopped.unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[tokio::test]
    #[ignore = "requires interactive Windows with a default HTTP browser and loopback access"]
    async fn native_shell_open_url_delivers_query_and_fragment_to_local_browser() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        const QUERY: &str = "?q=a%2Fb&n=1+2";
        const FRAGMENT: &str = "#section%20one";
        const PAGE: &str = r#"<!doctype html><script>fetch('/proof?search='+encodeURIComponent(location.search)+'&hash='+encodeURIComponent(location.hash));</script><p>FlyDive W3.9 URL fixture</p>"#;
        let desktop = Win32Desktop::new().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            desktop
                .open_url(&format!("http://{address}/cancelled"), cancel)
                .await
                .unwrap(),
            DispatchDisposition::NotDispatched
        );
        assert!(
            timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err()
        );
        assert!(matches!(
            desktop
                .open_url("file:///w39-fixture", CancellationToken::new())
                .await,
            Err(DesktopError::InvalidInput(_))
        ));
        let url = format!("http://{address}/w39{QUERY}{FRAGMENT}");
        let readback = async {
            let mut requested_page = false;
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                // A browser may preconnect without sending a request.
                let read = timeout(Duration::from_secs(1), async {
                    loop {
                        let count = stream.read(&mut buffer).await.unwrap();
                        if count == 0 {
                            return false;
                        }
                        request.extend_from_slice(&buffer[..count]);
                        assert!(request.len() <= 16 * 1024);
                        if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                            return true;
                        }
                    }
                })
                .await;
                if !read.unwrap_or(false) {
                    continue;
                }
                let header = String::from_utf8_lossy(&request);
                let path = header
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                assert_ne!(path, "/cancelled");
                let body = if path.starts_with("/w39") {
                    assert_eq!(path, format!("/w39{QUERY}"));
                    requested_page = true;
                    PAGE
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                if path.starts_with("/proof?") {
                    assert!(requested_page);
                    let observed = url::Url::parse(&format!("http://{address}{path}")).unwrap();
                    let query: std::collections::HashMap<_, _> = observed.query_pairs().collect();
                    assert_eq!(query["search"], QUERY);
                    assert_eq!(query["hash"], FRAGMENT);
                    break;
                }
            }
        };
        let (dispatch, proof) = tokio::join!(
            desktop.open_url(&url, CancellationToken::new()),
            timeout(Duration::from_secs(15), readback)
        );
        assert_eq!(dispatch.unwrap(), DispatchDisposition::Dispatched);
        proof.expect("browser did not visit the literal URL and report its fragment");
    }
}

mod capture {
    use super::{overlay, rect, support::Harness};
    use flydive::{
        bench::BenchSession,
        daemon::{LocalIpcClient, watch::Watcher},
        desktop::{CaptureRequest, DesktopBackend, FakeDesktop, MonitorInfo},
        host::{Host, IpcHost, LocalHost},
        models::{DecisionPlan, NoopDecider, SessionMeter},
        overlay::{FakeOverlay, Overlay, hud_snapshot::Exclusion},
    };
    use std::sync::{Arc, atomic::Ordering};
    use tokio_util::sync::CancellationToken;

    fn watcher(desktop: Arc<dyn DesktopBackend>, hud: Arc<dyn Overlay>) -> Watcher {
        Watcher::new(
            &Default::default(),
            DecisionPlan::Local,
            SessionMeter::new(None),
            Arc::new(NoopDecider),
            desktop,
            hud,
        )
    }

    #[test]
    fn sharing_requires_opt_in_and_effective_exclusion_on_all_three_windows() {
        assert!(!overlay::HudOptions::default().share_annotations);
        assert_eq!(Exclusion::verify([true; 3], || true), Exclusion::All);
        assert_eq!(Exclusion::verify([true; 3], || false), Exclusion::Mixed);
        for missing in 0..3 {
            let mut readback = [true; 3];
            readback[missing] = false;
            assert_eq!(
                Exclusion::verify(readback, || unreachable!()),
                Exclusion::Mixed
            );
        }
        assert_eq!(
            Exclusion::verify([false; 3], || unreachable!()),
            Exclusion::None
        );
        #[cfg(not(windows))]
        assert!(matches!(
            overlay::platform_overlay_with_options(overlay::HudOptions {
                share_annotations: true,
                ..Default::default()
            }),
            Err(overlay::OverlayError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn watcher_nests_with_foreground_capture_without_replacing_its_pin() {
        let desktop = Arc::new(
            FakeDesktop::with_monitors(vec![MonitorInfo {
                id: "main".into(),
                bounds: rect(-12, 0, 64, 48),
                scale_factor: 1.0,
                primary: true,
                work_area: None,
            }])
            .unwrap(),
        );
        let hud = Arc::new(FakeOverlay::new());
        let watch = watcher(desktop.clone(), hud.clone());
        let first = desktop.observe(Default::default()).await.unwrap();
        let pins = desktop.observation_metadata();
        hud.hide_for_capture().await.unwrap();
        let cancel = CancellationToken::new();
        let (a, b) = tokio::join!(watch.capture(&cancel), watch.capture(&cancel));
        for frame in [a.unwrap(), b.unwrap()] {
            assert_eq!(frame.observation_id, 0);
            assert_eq!(frame.frame, first.frame);
        }
        assert!(hud.is_hidden());
        hud.restore_after_capture().await.unwrap();
        assert!(!hud.is_hidden());
        assert_eq!(desktop.observation_metadata(), pins);
        let next = desktop.observe(Default::default()).await.unwrap();
        assert_eq!(next.observation_id, first.observation_id + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn watcher_balances_failure_timeout_and_cancel_and_refuses_published_ids() {
        let io = Arc::new(Harness::default());
        let watch = watcher(io.clone(), io.clone());
        let cancel = CancellationToken::new();
        // Harness deliberately uses the publishing trait default.
        assert!(watch.capture(&cancel).await.is_none());
        io.fail_capture.store(true, Ordering::Relaxed);
        assert!(watch.capture(&cancel).await.is_none());
        io.fail_capture.store(false, Ordering::Relaxed);
        io.stall_capture.store(true, Ordering::Relaxed);
        assert!(watch.capture(&cancel).await.is_none());
        let mut sample = std::pin::pin!(watch.capture(&cancel));
        assert!(futures::poll!(&mut sample).is_pending());
        cancel.cancel();
        assert!(sample.await.is_none());
        assert!(watch.capture(&cancel).await.is_none());
        assert_eq!(
            *io.trace.lock().unwrap(),
            [
                "hide",
                "observe",
                "restore",
                "hide",
                "observe",
                "restore",
                "hide",
                "observe",
                "capturing",
                "restore",
                "hide",
                "observe",
                "capturing",
                "restore",
            ]
        );
    }

    #[tokio::test]
    async fn local_bench_and_mcp_wait_for_restore_on_success_and_error() {
        let io = Arc::new(Harness::default());
        let host = LocalHost::new(io.start().await);
        let session = BenchSession::Local(&host);
        session.capture(&*io).await.unwrap();
        host.observe(Default::default(), None).await.unwrap();
        io.fail_capture.store(true, Ordering::Relaxed);
        assert!(session.capture(&*io).await.is_err());
        assert!(host.observe(Default::default(), None).await.is_err());
        assert!(
            io.trace
                .lock()
                .unwrap()
                .ends_with(&["hide", "observe", "restore"].repeat(4))
        );
    }

    #[tokio::test]
    async fn observe_only_and_attached_bench_propagate_native_capture_unavailability() {
        let io = Harness::default();
        let remote = IpcHost::new(Arc::new(LocalIpcClient::new("unused")));
        let desktop: &dyn DesktopBackend = &io;
        #[cfg(windows)]
        let external = std::env::var_os("FLYDIVE_TEST_FOREIGN_HUD")
            .map(|_| flydive::desktop::Win32Desktop::new().unwrap());
        #[cfg(windows)]
        let desktop = external
            .as_ref()
            .map_or(desktop, |d| d as &dyn DesktopBackend);
        for session in [
            BenchSession::Observe(CaptureRequest::default()),
            BenchSession::Attached(&remote, CaptureRequest::default()),
        ] {
            io.fail_capture.store(false, Ordering::Relaxed);
            session.capture(&io).await.unwrap();
            io.fail_capture.store(true, Ordering::Relaxed);
            assert!(matches!(
                session.capture(desktop).await,
                Err(flydive::bench::BenchError::Desktop(
                    flydive::desktop::DesktopError::Unavailable(_)
                ))
            ));
        }
    }

    #[cfg(windows)]
    mod native {
        use super::*;
        use flydive::{
            desktop::{Observation, Win32Desktop},
            overlay::{
                CaptureStrategy, ConfirmPreview, HudContext, HudOptions, HudPresentation,
                NativeOverlay, OverlayShape, PillState, ReviewDetails, ReviewPrompt, Scene,
                TrustedPresentation, hud_snapshot, panel::QuickPanel,
            },
            recording::RecordingState,
        };
        use std::{
            ptr::{null, null_mut},
            time::Duration,
        };
        use windows_sys::{
            Win32::{
                Graphics::{
                    Dwm::DwmFlush,
                    Gdi::{
                        BitBlt, CAPTUREBLT, CLR_INVALID, CreateCompatibleBitmap,
                        CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel, ReleaseDC,
                        SRCCOPY, SelectObject,
                    },
                },
                UI::{HiDpi::*, WindowsAndMessaging::*},
            },
            core::w,
        };

        // Independent screen reader. Deliberately bypass the FlyDive capture
        // guard so this can see the same layered pixels as an external client.
        fn external(x: i32, y: i32) -> [u8; 3] {
            unsafe {
                let previous =
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                assert!(!previous.is_null());
                assert!(DwmFlush() >= 0);
                let screen = GetDC(null_mut());
                let dc = CreateCompatibleDC(screen);
                let bitmap = CreateCompatibleBitmap(screen, 1, 1);
                let old = SelectObject(dc, bitmap);
                let ok = BitBlt(dc, 0, 0, 1, 1, screen, x, y, SRCCOPY | CAPTUREBLT);
                let color = GetPixel(dc, 0, 0);
                SelectObject(dc, old);
                DeleteObject(bitmap);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
                SetThreadDpiAwarenessContext(previous);
                assert_ne!(ok, 0);
                assert_ne!(color, CLR_INVALID);
                let [r, g, b, _] = color.to_le_bytes();
                [r, g, b]
            }
        }

        fn rgb(frame: &Observation, x: i32, y: i32) -> [u8; 3] {
            let [r, g, b, _] = frame
                .frame
                .get_pixel(x.abs_diff(frame.bounds.x), y.abs_diff(frame.bounds.y))
                .0;
            [r, g, b]
        }

        fn check_windows(passive: bool) {
            let (mut private, mut exposed) = (0, 0);
            unsafe {
                let mut hwnd = null_mut();
                loop {
                    hwnd = FindWindowExW(null_mut(), hwnd, w!("FlyDive.Layer"), null());
                    if hwnd.is_null() {
                        break;
                    }
                    let mut pid = 0;
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    if pid != std::process::id() {
                        continue;
                    }
                    let mut affinity = WDA_NONE;
                    assert_ne!(GetWindowDisplayAffinity(hwnd, &mut affinity), 0);
                    if affinity == WDA_EXCLUDEFROMCAPTURE {
                        private += 1;
                    } else {
                        exposed += 1;
                        assert_eq!(affinity, WDA_NONE);
                        assert!(GetPropW(hwnd, w!("FlyDive.Pill")).is_null());
                        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                        assert_ne!(style & WS_EX_TRANSPARENT, 0);
                        assert_ne!(style & WS_EX_NOACTIVATE, 0);
                        assert_ne!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_DISABLED, 0);
                        assert_ne!(IsWindowVisible(hwnd), 0);
                    }
                }
            }
            assert_eq!((private, exposed), (3, i32::from(passive)));
        }

        async fn exercise(share: bool) {
            let desktop = Arc::new(Win32Desktop::new().unwrap());
            let clean = desktop.observe(Default::default()).await.unwrap();
            let options = HudOptions {
                share_annotations: true,
                ..Default::default()
            };
            let hud = if share {
                NativeOverlay::with_options(options).expect("effective WDA required")
            } else {
                assert!(matches!(
                    NativeOverlay::with_options(options),
                    Err(overlay::OverlayError::Unavailable(_))
                ));
                NativeOverlay::new().unwrap()
            };
            let hud = Arc::new(hud);
            let _recording = hud_snapshot::begin_recording(true);
            let mut panel = QuickPanel::default();
            panel.recording.state = RecordingState::Recording;
            hud.set_quick_panel(panel);
            let mut scene = Scene {
                revision: 1,
                bounds: clean.bounds,
                shapes: vec![],
                pill: PillState::Running,
            };
            hud.present(scene.clone()).await.unwrap();
            if share {
                check_windows(false);
                hud.toggle_quick_panel();
            }
            let (x, y) = (96, 320);
            scene.shapes.push(OverlayShape::Box {
                bounds: rect(x, y - 32, 64, 64),
            });
            hud.present(scene.clone()).await.unwrap();
            let baseline = rgb(&clean, x, y);
            let marked = external(x, y);
            assert_ne!(marked, baseline);
            // The child has neither the visibility callback nor a HUD snapshot.
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "capture::observe_only_and_attached_bench_propagate_native_capture_unavailability"])
                .env("FLYDIVE_TEST_FOREIGN_HUD", "1")
                .output().unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "{child:?}"
            );
            if share {
                check_windows(true);
                let snapshot = hud_snapshot::for_recording(true).unwrap().unwrap();
                for layer in [&snapshot.pill, &snapshot.panel] {
                    let (bounds, _) = layer.as_ref().unwrap();
                    let cx = bounds.x + (bounds.width / 2) as i32;
                    let cy = bounds.y + (bounds.height / 2) as i32;
                    assert_eq!(external(cx, cy), rgb(&clean, cx, cy));
                }
            }
            assert!(hud_snapshot::for_recording(false).is_err());
            hud.hide_for_capture().await.unwrap();
            hud.hide_for_capture().await.unwrap();
            assert_eq!(hud.hud_diagnostics().unwrap().1, CaptureStrategy::Hide);
            hud.restore_after_capture().await.unwrap();
            assert_eq!(external(x, y), baseline);
            assert!(hud_snapshot::for_recording(false).is_err());
            hud.restore_after_capture().await.unwrap();
            assert_eq!(external(x, y), marked);

            let failed = Arc::new(Harness::default());
            failed.fail_capture.store(true, Ordering::Relaxed);
            let watch = watcher(failed.clone(), hud.clone());
            let cancel = CancellationToken::new();
            assert!(watch.capture(&cancel).await.is_none());
            assert_eq!(external(x, y), marked);
            failed.fail_capture.store(false, Ordering::Relaxed);
            failed.stall_capture.store(true, Ordering::Relaxed);
            let mut sample = std::pin::pin!(watch.capture(&cancel));
            assert!(futures::poll!(&mut sample).is_pending());
            cancel.cancel();
            assert!(sample.await.is_none());
            assert_eq!(external(x, y), marked);

            let remote = IpcHost::new(Arc::new(LocalIpcClient::new("unused")));
            let watch = watcher(desktop.clone(), hud.clone());
            let cancel = CancellationToken::new();
            let (sample, foreground) =
                tokio::join!(watch.capture(&cancel), desktop.observe(Default::default()));
            let sample = sample.unwrap();
            assert_eq!(sample.observation_id, 0);
            for frame in [
                sample,
                foreground.unwrap(),
                BenchSession::Observe(Default::default())
                    .capture(&*desktop)
                    .await
                    .unwrap(),
                BenchSession::Attached(&remote, Default::default())
                    .capture(&*desktop)
                    .await
                    .unwrap(),
            ] {
                assert_eq!(rgb(&frame, x, y), baseline);
            }
            assert_eq!(external(x, y), marked);

            if share {
                let prompt = ReviewPrompt {
                    review_id: 1,
                    presentation_id: 9,
                    details: ReviewDetails::from_summary("review ".repeat(200)),
                    deadline: tokio::time::Instant::now() + Duration::from_secs(30),
                };
                scene.pill = PillState::Reviewing(prompt.clone());
                let context = HudContext {
                    presentation: HudPresentation::Trusted(TrustedPresentation::DesktopReview {
                        prompt,
                        preview: Some(ConfirmPreview::drag((x, y), (x + 100, y))),
                    }),
                    ..Default::default()
                };
                hud.present_hud(scene, context).await.unwrap();
                check_windows(false);
                assert_eq!(external(x, y), baseline);
                assert_eq!(external(x + 50, y), rgb(&clean, x + 50, y));
                hud.hide_for_capture().await.unwrap();
                hud.restore_after_capture().await.unwrap();
                check_windows(false);
            }
        }

        #[tokio::test]
        #[ignore = "requires a static interactive Windows desktop with effective WDA"]
        async fn effective_wda_exposes_only_passive_pixels_to_layered_gdi() {
            exercise(true).await;
        }

        #[tokio::test]
        #[ignore = "requires a static interactive Windows desktop without effective WDA"]
        async fn ineffective_wda_refuses_sharing_and_hides_every_layer_for_gdi() {
            exercise(false).await;
        }
    }
}

#[cfg(windows)]
mod text_boxes {
    use flydive::{
        desktop::{DesktopBackend, Rect},
        overlay::{Answer, NativeOverlay, Overlay, PillState, Scene},
    };
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_sys::{
        Win32::{
            Foundation::{HWND, POINT, RECT},
            Graphics::Gdi::ScreenToClient,
            System::{
                DataExchange::{
                    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
                    SetClipboardData,
                },
                Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            },
            UI::{
                HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                    SetThreadDpiAwarenessContext,
                },
                Input::KeyboardAndMouse::*,
                WindowsAndMessaging::*,
            },
        },
        core::w,
    };

    const TEXT: u32 = 13;

    /// How much of `window` a capture shows as the background of our boxes.
    fn visible_part(frame: &flydive::desktop::Observation, window: HWND) -> f32 {
        let r = bounds(window);
        let (mut ours, mut all) = (0, 0);
        for y in r.top.max(0)..r.bottom {
            for x in r.left.max(0)..r.right {
                let pixel = frame
                    .frame
                    .get_pixel(x.abs_diff(frame.bounds.x), y.abs_diff(frame.bounds.y));
                ours += u32::from(pixel.0[..3] == [0x14, 0x15, 0x18]);
                all += 1;
            }
        }
        ours as f32 / all as f32
    }

    fn clipboard() -> Option<String> {
        unsafe {
            assert_ne!(OpenClipboard(null_mut()), 0);
            let memory = GetClipboardData(TEXT);
            let text = (!memory.is_null()).then(|| {
                let units = GlobalLock(memory).cast::<u16>();
                let length = (0..).take_while(|&i| *units.add(i) != 0).count();
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(units, length));
                GlobalUnlock(memory);
                text
            });
            CloseClipboard();
            text
        }
    }

    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                assert_ne!(OpenClipboard(null_mut()), 0);
                let units: Vec<u16> = self.0.encode_utf16().chain([0]).collect();
                let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
                std::ptr::copy_nonoverlapping(
                    units.as_ptr(),
                    GlobalLock(memory).cast(),
                    units.len(),
                );
                GlobalUnlock(memory);
                EmptyClipboard();
                SetClipboardData(TEXT, memory);
                CloseClipboard();
            }
        }
    }

    fn send(input: INPUT) {
        assert_eq!(
            unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) },
            1
        );
        std::thread::sleep(Duration::from_millis(8));
    }

    fn key(code: u16, unit: u16, flags: u32) {
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: code,
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn write(text: &str) {
        for unit in text.encode_utf16() {
            key(0, unit, KEYEVENTF_UNICODE);
            key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        }
    }

    fn chord(keys: &[u16]) {
        let extended = |code| {
            if [VK_HOME, VK_END, VK_LEFT, VK_RIGHT].contains(&code) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                0
            }
        };
        for code in keys {
            key(*code, 0, extended(*code));
        }
        for code in keys.iter().rev() {
            key(*code, 0, extended(*code) | KEYEVENTF_KEYUP);
        }
    }

    fn button(flags: u32) {
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
    }

    fn click((x, y): (i32, i32), times: usize) {
        unsafe { SetCursorPos(x, y) };
        for _ in 0..times {
            button(MOUSEEVENTF_LEFTDOWN);
            button(MOUSEEVENTF_LEFTUP);
        }
    }

    fn until(what: &str, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn bounds(window: HWND) -> RECT {
        let mut r = RECT::default();
        assert_ne!(unsafe { GetWindowRect(window, &mut r) }, 0);
        r
    }

    fn text(window: HWND) -> String {
        let mut units = [0u16; 512];
        let length = unsafe { GetWindowTextW(window, units.as_mut_ptr(), 512) };
        String::from_utf16_lossy(&units[..length as usize])
    }

    /// Our two text popups, told apart by the read-only style.
    fn boxes() -> (HWND, HWND) {
        let (mut editor, mut label) = (null_mut(), null_mut());
        let mut popup = null_mut();
        loop {
            popup = unsafe { FindWindowExW(null_mut(), popup, w!("FlyDive.Text"), null()) };
            if popup.is_null() {
                return (editor, label);
            }
            let edit = unsafe { FindWindowExW(popup, null_mut(), w!("EDIT"), null()) };
            if unsafe { GetWindowLongW(edit, GWL_STYLE) } & ES_READONLY != 0 {
                label = edit;
            } else {
                editor = edit;
            }
        }
    }

    fn foreground() -> HWND {
        unsafe { GetForegroundWindow() }
    }

    /// Another program's text field, on its own thread.
    fn behind() -> HWND {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("EDIT"),
                null(),
                WS_POPUP | WS_VISIBLE | WS_BORDER,
                200,
                500,
                500,
                160,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            send.send(window as usize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        receive.recv().unwrap() as HWND
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "types and clicks on the real desktop, and needs a clipboard that holds text"]
    async fn real_keys_and_clicks_edit_copy_and_keep_the_draft() {
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _restore = Restore(clipboard().expect("a clipboard that holds text"));
        let behind = behind();
        let hud = NativeOverlay::new().unwrap();
        let mut scene = Scene {
            revision: 1,
            bounds: Rect {
                x: 0,
                y: 0,
                width: unsafe { GetSystemMetrics(SM_CXSCREEN) } as u32,
                height: unsafe { GetSystemMetrics(SM_CYSCREEN) } as u32,
            },
            shapes: vec![],
            pill: PillState::Ready,
        };
        hud.present(scene.clone()).await.unwrap();
        click((400, 580), 1);
        until("the other program has the keyboard", || {
            foreground() == behind
        });

        scene.pill = PillState::Editing;
        hud.present(scene.clone()).await.unwrap();
        let (editor, label) = boxes();
        let editor_popup = unsafe { GetParent(editor) };
        until("the command box has the keyboard", || {
            foreground() == editor_popup
        });
        write("Gửi Phương lời chào");
        until("Vietnamese text arrives", || {
            text(editor) == "Gửi Phương lời chào"
        });
        // Ctrl+Shift+Left twice selects two words.
        chord(&[VK_CONTROL, VK_SHIFT, VK_LEFT]);
        chord(&[VK_CONTROL, VK_SHIFT, VK_LEFT]);
        chord(&[VK_CONTROL, u16::from(b'C')]);
        until("Ctrl+C copies the selection", || {
            clipboard().as_deref() == Some("lời chào")
        });
        chord(&[VK_END]);
        write(", ");
        chord(&[VK_CONTROL, u16::from(b'V')]);
        until("Ctrl+V pastes at the caret", || {
            text(editor) == "Gửi Phương lời chào, lời chào"
        });
        // A double click selects the first word, typing replaces it.
        let r = bounds(editor);
        click((r.left + 8, (r.top + r.bottom) / 2), 2);
        write("Nhắn ");
        until("typing replaces the double-clicked word", || {
            text(editor) == "Nhắn Phương lời chào, lời chào"
        });
        chord(&[VK_CONTROL, u16::from(b'A')]);
        chord(&[VK_CONTROL, u16::from(b'X')]);
        until("Ctrl+X cuts everything", || text(editor).is_empty());
        chord(&[VK_CONTROL, u16::from(b'V')]);
        let draft = "Nhắn Phương lời chào, lời chào";
        until("the cut text comes back", || text(editor) == draft);

        // Click outside, as the person did, then open the box again.
        click((400, 580), 1);
        until("the other program has the keyboard", || {
            foreground() == behind
        });
        scene.pill = PillState::Paused;
        hud.present(scene.clone()).await.unwrap();
        assert_eq!(unsafe { IsWindowVisible(editor) }, 0);
        assert_eq!(foreground(), behind);
        scene.pill = PillState::Editing;
        hud.present(scene.clone()).await.unwrap();
        until("the command box has the keyboard again", || {
            foreground() == editor_popup
        });
        assert_eq!(text(editor), draft);
        write("!");
        until("the caret kept its place", || {
            text(editor) == format!("{draft}!")
        });
        assert_eq!(text(behind), "", "keys leaked into the other program");

        // The answer label.
        let answer = format!(
            "Nhập mật khẩu vào ô bên cạnh.\nSau đó nhấn Enter.{}",
            " Cứ từ từ.".repeat(70)
        );
        let mut shown = Answer::new(&answer).unwrap();
        assert!(shown.text.len() < shown.full.len());
        shown.near = Some(Rect {
            x: 200,
            y: 500,
            width: 500,
            height: 160,
        });
        hud.set_answer(Some(shown));
        scene.pill = PillState::Ready;
        hud.present(scene.clone()).await.unwrap();
        until("the label shows", || {
            foreground() == behind && unsafe { IsWindowVisible(label) != 0 }
        });
        let r = bounds(label);
        assert!(r.left > 700, "beside the field, not on it");
        unsafe { SetCursorPos(r.left + 1, r.top + 8) };
        button(MOUSEEVENTF_LEFTDOWN);
        unsafe { SetCursorPos(r.right + 30, r.top + 8) };
        std::thread::sleep(Duration::from_millis(60));
        button(MOUSEEVENTF_LEFTUP);
        until("a click gives the label the keyboard", || {
            foreground() == unsafe { GetParent(label) }
        });
        chord(&[VK_CONTROL, u16::from(b'C')]);
        until("the dragged line is copied", || {
            clipboard().as_deref() == Some("Nhập mật khẩu vào ô bên cạnh.")
        });
        until("the keyboard goes back", || foreground() == behind);
        write("ok");
        until("the other program types again", || text(behind) == "ok");
        assert_ne!(unsafe { IsWindowVisible(label) }, 0);

        // A running command clicks through it.
        let middle = POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        assert_eq!(unsafe { WindowFromPoint(middle) }, label);
        scene.pill = PillState::Running;
        hud.present(scene.clone()).await.unwrap();
        let mut client = middle;
        unsafe { ScreenToClient(label, &mut client) };
        let hit = unsafe { WindowFromPoint(middle) };
        assert!(hit != label && hit != unsafe { GetParent(label) });

        // Neither box reaches a screenshot, not even with a draft in it.
        scene.pill = PillState::Editing;
        hud.present(scene.clone()).await.unwrap();
        until("the draft shows again", || {
            foreground() == editor_popup && unsafe { IsWindowVisible(label) != 0 }
        });
        let desktop = flydive::desktop::Win32Desktop::new().unwrap();
        let frame = desktop.observe(Default::default()).await.unwrap();
        for window in [editor_popup, unsafe { GetParent(label) }] {
            let part = visible_part(&frame, window);
            assert!(part < 0.2, "a capture shows {part} of a private box");
        }
        scene.pill = PillState::Ready;
        hud.present(scene).await.unwrap();
        until("the other program has the keyboard", || {
            foreground() == behind
        });

        // The two buttons, in the top right corner.
        let popup = unsafe { GetParent(label) };
        let r = bounds(popup);
        let scale = unsafe { GetDpiForWindow(popup) } as f32 / 96.;
        let at = |from_right: f32| {
            (
                r.right - (from_right * scale) as i32,
                r.top + (16. * scale) as i32,
            )
        };
        click(at(40.), 1);
        until("the copy button copies the whole answer", || {
            clipboard().is_some_and(|text| text.replace("\r\n", "\n") == answer)
        });
        assert_ne!(unsafe { IsWindowVisible(popup) }, 0);
        click(at(16.), 1);
        until("the close button closes the label", || unsafe {
            IsWindowVisible(popup) == 0
        });
        assert_eq!(foreground(), behind);
        unsafe { PostMessageW(behind, WM_CLOSE, 0, 0) };
    }
}

/// Never moves the real pointer or takes the focus, so it can run anywhere.
#[cfg(windows)]
mod own_pointer {
    use flydive::{
        config::ControlSettings,
        desktop::{
            CaptureRequest, DesktopBackend, MouseButton, NormPoint, Primitive, Win32Desktop,
        },
    };
    use std::{
        ptr::{null, null_mut},
        sync::{Mutex, mpsc},
        time::Duration,
    };
    use tokio_util::sync::CancellationToken;
    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::*,
            },
        },
        core::{PCWSTR, w},
    };

    const LEFT: i32 = 260;
    const TOP: i32 = 180;
    /// Window, message, keys and point.
    type Seen = (usize, u32, usize, i32, i32);
    static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());

    unsafe extern "system" fn record(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if (WM_MOUSEMOVE..=WM_MOUSEWHEEL).contains(&msg) {
            let (x, y) = (i32::from(lp as i16), i32::from((lp >> 16) as i16));
            SEEN.lock().unwrap().push((hwnd as usize, msg, wp, x, y));
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// A small window that keeps every mouse message. Its class is named like
    /// a window that takes drags by message.
    fn fixture(class: PCWSTR, top: i32) -> usize {
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let (send, receive) = mpsc::channel();
        let class = class as usize;
        std::thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(record),
                lpszClassName: class as PCWSTR,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.lpszClassName,
                null(),
                WS_POPUP | WS_VISIBLE,
                LEFT,
                top,
                200,
                120,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            send.send(window as usize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        });
        let window = receive.recv().unwrap();
        assert_ne!(window, 0);
        window
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn clicks_and_scrolling_arrive_while_the_real_pointer_stays() {
        let window = fixture(w!("Chrome_FlyDiveFixture"), TOP);
        let cursor = || {
            let mut point = POINT::default();
            assert_ne!(unsafe { GetCursorPos(&mut point) }, 0);
            (point.x, point.y)
        };
        let foreground = || unsafe { GetForegroundWindow() } as usize;
        let before = (cursor(), foreground());
        assert_ne!(before.1, window);
        let desktop = Win32Desktop::with_settings(&ControlSettings {
            pointer: flydive::config::PointerMode::Virtual,
            ..Default::default()
        })
        .unwrap();
        assert!(!desktop.shares_mouse());
        let frame = desktop.observe(CaptureRequest::default()).await.unwrap();
        let at = |x: i32, y: i32| NormPoint::from_pixel(frame.bounds, LEFT + x, TOP + y).unwrap();
        for primitive in [
            Primitive::Click {
                point: at(40, 30),
                button: MouseButton::Left,
                count: 2,
            },
            Primitive::Click {
                point: at(90, 60),
                button: MouseButton::Right,
                count: 1,
            },
            Primitive::Scroll {
                target: at(90, 60),
                delta: -2,
            },
            Primitive::Press {
                button: MouseButton::Left,
            },
            Primitive::Press {
                button: MouseButton::Right,
            },
            Primitive::Release {
                button: MouseButton::Left,
            },
            Primitive::Release {
                button: MouseButton::Right,
            },
        ] {
            let pressed = matches!(primitive, Primitive::Press { .. });
            desktop
                .apply(frame.observation_id, primitive, CancellationToken::new())
                .await
                .unwrap();
            assert!(!pressed || desktop.shares_mouse());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let own = desktop.observe_passive(CaptureRequest::default()).await;
        let own = own.unwrap().pointer.unwrap();
        assert_eq!(
            own.point.to_pixel(frame.bounds).unwrap(),
            (LEFT + 90, TOP + 60)
        );
        assert!(!desktop.shares_mouse());
        assert_eq!((cursor(), foreground()), before);
        unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
        let seen = SEEN.lock().unwrap();
        let presses: Vec<_> = seen
            .iter()
            .filter(|m| m.0 == window && m.1 != WM_MOUSEMOVE)
            .map(|m| (m.1, m.2, m.3, m.4))
            .collect();
        let turn = 120usize.wrapping_neg() << 16;
        let screen = (LEFT + 90, TOP + 60);
        assert_eq!(
            presses,
            [
                (WM_LBUTTONDOWN, 1, 40, 30),
                (WM_LBUTTONUP, 0, 40, 30),
                (WM_LBUTTONDBLCLK, 1, 40, 30),
                (WM_LBUTTONUP, 0, 40, 30),
                (WM_RBUTTONDOWN, 2, 90, 60),
                (WM_RBUTTONUP, 0, 90, 60),
                (WM_MOUSEWHEEL, turn, screen.0, screen.1),
                (WM_MOUSEWHEEL, turn, screen.0, screen.1),
                (WM_LBUTTONDOWN, 1, 90, 60),
                (WM_RBUTTONDOWN, 3, 90, 60),
                (WM_LBUTTONUP, 2, 90, 60),
                (WM_RBUTTONUP, 0, 90, 60),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_curved_drag_reaches_the_window_point_by_point() {
        let window = fixture(w!("Chrome_FlyDiveCurve"), 300);
        let desktop = Win32Desktop::with_settings(&ControlSettings {
            pointer: flydive::config::PointerMode::Virtual,
            ..Default::default()
        })
        .unwrap();
        let frame = desktop.observe(CaptureRequest::default()).await.unwrap();
        let at = |x: i32, y: i32| NormPoint::from_pixel(frame.bounds, LEFT + x, 300 + y).unwrap();
        let drag = Primitive::Drag {
            from: at(20, 60),
            to: at(180, 60),
            button: MouseButton::Left,
            via: vec![at(60, 20), at(100, 60), at(140, 100)],
        };
        desktop
            .apply(frame.observation_id, drag, CancellationToken::new())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
        let seen: Vec<_> = SEEN
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.0 == window)
            .map(|m| (m.1, m.2, m.3, m.4))
            .collect();
        let down = seen.iter().position(|m| m.0 == WM_LBUTTONDOWN).unwrap();
        let up = seen.iter().position(|m| m.0 == WM_LBUTTONUP).unwrap();
        assert_eq!((seen[down].2, seen[down].3), (20, 60));
        assert_eq!((seen[up].2, seen[up].3), (180, 60));
        let way = &seen[down + 1..up];
        println!("{} samples", way.len());
        // Every sample says that the button is down.
        assert!(way.iter().all(|m| m.0 == WM_MOUSEMOVE && m.1 == 1));
        // 280 ms at 60 a second. A coarse timer would give half of that.
        assert!(way.len() >= 13, "{way:?}");
        for (x, y) in [(60, 20), (100, 60), (140, 100)] {
            let near = |m: &&(u32, usize, i32, i32)| (m.2 - x).abs().max((m.3 - y).abs()) <= 12;
            assert!(way.iter().any(|m| near(&m)), "({x}, {y}): {way:?}");
        }
    }
}
