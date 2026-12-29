//! Exercise process-global filters and the real worker in fresh processes.
//! No test changes HOME, subscriber state or panic hooks in the parent runner.
use flydive::{
    config::{AppConfig, UplinkConfig, UplinkKind},
    control::{self, Action, Update},
    daemon::{IpcRequest, IpcResponse},
    desktop::{self, InputKind},
    logging::{self, LogFormat, LogOverrides, LoggingSettings, ProcessRole},
    models::{BrainEvent, BrainInput, SpeechEvent, Target},
};
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[path = "control_support.rs"]
pub mod support;

const BIN: &str = env!("CARGO_BIN_EXE_flydive");
const PRIVATE: &str = "PRIVATE_CANARY";
const CHILD: &str = "FLYDIVE_LOG_CASE";

fn isolated(exe: impl AsRef<std::ffi::OsStr>, home: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("FLYDIVE_SESSION")
        .env_remove("FLYDIVE_DAEMON_BOOTSTRAP")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null());
    cmd
}

fn binary(home: &Path) -> Command {
    isolated(BIN, home)
}

fn checked(out: Output) -> Output {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn current() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn probe(name: &str, home: &Path) -> Command {
    let mut command = isolated(std::env::current_exe().unwrap(), home);
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name);
    command
}

fn install(level: &str, format: LogFormat, file: Option<PathBuf>, limit: u64) -> logging::Guard {
    let hook = std::panic::take_hook();
    let guard = logging::install(
        &LoggingSettings {
            level: level.into(),
            format,
            max_file_bytes: limit,
            file: None,
        },
        &LogOverrides {
            file,
            ..Default::default()
        },
        ProcessRole::Foreground,
    )
    .unwrap();
    std::panic::set_hook(hook);
    guard
}

fn capture(name: &str, level: &str, env: Option<&str>, run: impl FnOnce()) -> Option<String> {
    if std::env::var(CHILD).as_deref() == Ok(name) {
        let guard = install(level, LogFormat::Jsonl, None, 0);
        run();
        let started = Instant::now();
        guard.shutdown();
        if started.elapsed() >= Duration::from_millis(190) {
            std::thread::sleep(Duration::from_secs(1));
        }
        return None;
    }
    let home = tempdir().unwrap();
    let mut child = probe(name, home.path());
    if let Some(value) = env {
        child.env("RUST_LOG", value);
    }
    let output = checked(child.output().unwrap());
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    let log = String::from_utf8(output.stderr).unwrap();
    for line in log.lines() {
        assert!(serde_json::from_str::<Value>(line).unwrap()["fields"].is_object());
    }
    Some(log)
}

fn records(log: &str) -> Vec<Value> {
    log.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn default_is_warn() {
    assert_eq!(LoggingSettings::default().level, "warn");
    let Some(log) = capture(
        "default_is_warn",
        &LoggingSettings::default().level,
        None,
        || {
            tracing::info!(target:"flydive::cli","quiet");
            tracing::warn!(target:"flydive::desktop","visible");
            tracing::error!(target:"flydive::daemon","failure");
        },
    ) else {
        return;
    };
    assert!(!log.contains("quiet") && log.contains("visible") && log.contains("failure"));
    assert_eq!(records(&log).len(), 2);
}

#[test]
fn domain_aliases_expand() {
    let spec = "off,app=debug,daemon=debug,control=debug,desktop=debug,models=debug,media=debug,ui=debug,data=debug";
    let Some(log) = capture("domain_aliases_expand", spec, None, || {
        macro_rules! send { ($($target:literal),+) => {$(tracing::debug!(target:$target,"alias");)+}; }
        send!(
            "flydive::cli",
            "flydive::mcp",
            "flydive::fluidity",
            "flydive::control::owner",
            "flydive::surface",
            "flydive::models::brain",
            "flydive::audio",
            "flydive::overlay",
            "flydive::telemetry"
        );
        tracing::trace!(target:"flydive::cli","disabled");
    }) else {
        return;
    };
    assert_eq!(records(&log).len(), 9, "{log}");
    assert!(!log.contains("disabled"));
}

#[test]
fn rust_log_raw_targets() {
    let Some(log) = capture(
        "rust_log_raw_targets",
        "off",
        Some("flydive::daemon::uplink=debug"),
        || {
            tracing::debug!(target:"flydive::daemon::uplink","visible");
            tracing::debug!(target:"flydive::daemon::server","different");
        },
    ) else {
        return;
    };
    assert!(log.contains("visible") && !log.contains("different"));
}

#[test]
fn third_party_trace_is_suppressed() {
    let Some(log) = capture(
        "third_party_trace_is_suppressed",
        "warn",
        Some("trace"),
        || {
            tracing::trace!(target:"reqwest::connect",body=PRIVATE,"wire");
            tracing::error!(target:"flydive_external",body=PRIVATE,"foreign");
            tracing::trace!(target:"flydive::models","owned");
        },
    ) else {
        return;
    };
    assert_eq!(records(&log).len(), 1);
    assert!(log.contains("owned") && !log.contains(PRIVATE));
}

fn config(home: &Path, text: &str) -> PathBuf {
    let path = home.join("settings.toml");
    fs::write(&path, format!("version=1\n{text}")).unwrap();
    path
}

#[test]
fn precedence_is_per_setting() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let cfg = config(
        home,
        "[logging]\nlevel='off'\nformat='text'\nfile='logs/base.log' # retained\n",
    );
    let mut cmd = binary(home);
    cmd.arg("--config").arg(&cfg).args([
        "--log",
        "app=debug",
        "--log-format",
        "jsonl",
        "usage",
        "--json",
    ]);
    let out = checked(cmd.output().unwrap());
    assert!(serde_json::from_slice::<Value>(&out.stdout).is_ok());
    let log = home.join("logs/base.log");
    assert_eq!(
        records(&fs::read_to_string(&log).unwrap())[0]["fields"]["message"],
        "logging_started"
    );
    let out = checked(cmd.env("RUST_LOG", "off").output().unwrap());
    assert!(out.stderr.is_empty());
    // Both lines are from the first start.
    assert_eq!(fs::read_to_string(log).unwrap().lines().count(), 2);
    checked(
        binary(home)
            .arg("--config")
            .arg(&cfg)
            .env("RUST_LOG", "flydive::cli=debug")
            .args(["usage", "--log", "error", "--log-file", "override.log"])
            .output()
            .unwrap(),
    );
    assert!(
        fs::read_to_string(home.join(".config/flydive/run/override.log"))
            .unwrap()
            .contains("DEBUG flydive::cli")
    );
    flydive::config::persist::save_runtime_settings(&cfg, &Default::default()).unwrap();
    assert!(
        fs::read_to_string(cfg)
            .unwrap()
            .contains("file='logs/base.log' # retained")
    );
}

#[test]
fn ui_polling_keeps_diagnostics_off_the_terminal() {
    use flydive::telemetry::{HistoryRecord, JsonlLedger, TelemetryEvent, TelemetrySink};

    const NAME: &str = "ui_polling_keeps_diagnostics_off_the_terminal";
    const MODE: &str = "FLYDIVE_TEST_UI_LOG";
    if std::env::var(CHILD).as_deref() == Ok(NAME) {
        let home = std::env::home_dir().unwrap();
        let mode = std::env::var(MODE).unwrap();
        let settings = LoggingSettings {
            file: Some("daemon.log".into()),
            format: LogFormat::Jsonl,
            max_file_bytes: if mode == "diskless" { 0 } else { 4096 },
            ..Default::default()
        };
        let flags = LogOverrides {
            file: (mode == "explicit").then(|| "chosen.log".into()),
            ..Default::default()
        };
        let hook = std::panic::take_hook();
        let guard = logging::install(&settings, &flags, ProcessRole::Ui).unwrap();
        std::panic::set_hook(hook);
        let ledger = JsonlLedger::new(home.join("telemetry")).unwrap();
        let record = HistoryRecord {
            timestamp_ms: 0,
            session_id: uuid::Uuid::new_v4(),
            generation_id: 1,
            turn_id: 1,
            state: control::SessionState::Ready,
            elapsed_ms: 1,
            steps: Default::default(),
        };
        ledger.record(TelemetryEvent::History(record)).unwrap();
        let path = ledger.base_dir().join("history-1970-01-01.jsonl");
        let good = fs::read(&path).unwrap();
        for i in 0..3 {
            if i == 2 {
                fs::write(&path, &good).unwrap();
                assert_eq!(ledger.history_records(usize::MAX).unwrap().len(), 1);
            }
            writeln!(
                fs::OpenOptions::new().append(true).open(&path).unwrap(),
                "{PRIVATE}"
            )
            .unwrap();
            for _ in 0..4 {
                assert_eq!(ledger.history_records(usize::MAX).unwrap().len(), 1);
            }
        }
        tracing::warn!(target: "flydive::tui", "unrelated_ui_warning");
        guard.shutdown();
        return;
    }
    for mode in ["default", "explicit", "diskless"] {
        let dir = tempdir().unwrap();
        let out = checked(probe(NAME, dir.path()).env(MODE, mode).output().unwrap());
        assert!(
            out.stderr.is_empty(),
            "{mode}: {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = dir.path().join(".config/flydive/run");
        assert!(!run.join("daemon.log.lock").exists());
        if mode == "diskless" {
            assert!(!run.exists());
            continue;
        }
        let log = run.join(if mode == "explicit" {
            "chosen.log"
        } else {
            "ui.log"
        });
        let text = fs::read_to_string(log).unwrap();
        assert!(!text.contains(PRIVATE));
        assert!(text.contains("unrelated_ui_warning"));
        let counts: Vec<_> = records(&text)
            .into_iter()
            .filter(|e| e["fields"]["message"] == "Skipped invalid ledger records")
            .map(|e| e["fields"]["skipped"].as_u64().unwrap())
            .collect();
        assert_eq!(counts, [1, 2, 1]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ui_leaves_configured_log_available_for_daemon() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::ptr::null_mut;
    const NAME: &str = "ui_leaves_configured_log_available_for_daemon";
    if std::env::var(CHILD).as_deref() == Ok(NAME) {
        let settings = LoggingSettings {
            file: Some("daemon.log".into()),
            ..Default::default()
        };
        logging::install(&settings, &LogOverrides::default(), ProcessRole::Daemon)
            .unwrap()
            .shutdown();
        return;
    }
    let dir = tempdir().unwrap();
    let home = dir.path();
    let cfg = config(home, "[logging]\nfile='daemon.log'");
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty returns two owned descriptors. Keep the terminal live
    // while the daemon opens its writer after the UI's first output.
    let (master, slave) = unsafe {
        assert_eq!(
            libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()),
            0
        );
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    let mut command = binary(home);
    command
        .arg("--config")
        .arg(cfg)
        .arg("ui")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave);
    let mut ui = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut poll = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll receives a single live descriptor and a writable entry.
    assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
    let log = home.join(".config/flydive/run/daemon.log");
    assert!(!log.with_extension("log.lock").exists());
    checked(probe(NAME, home).output().unwrap());
    assert!(log.exists() && ui.try_wait().unwrap().is_none());
    ui.kill().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn daemon_stop_reaches_ipc_even_if_the_log_cannot_open() {
    use flydive::{
        daemon::{DaemonServer, spawn_ipc_server},
        overlay::FakeOverlay,
        telemetry::JsonlLedger,
    };

    for explicit in [false, true] {
        let dir = tempdir().unwrap();
        let home = dir.path();
        fs::write(home.join("blocked"), b"not a directory").unwrap();
        let cfg = config(home, "[logging]\nfile='blocked/daemon.log'");
        let server = DaemonServer::new(
            Arc::new(support::Harness::default()).start().await,
            Arc::new(FakeOverlay::new()),
            cfg.clone(),
            &AppConfig::from_file(&cfg).unwrap(),
            JsonlLedger::new(home.join("ledger")).unwrap(),
        )
        .unwrap();
        let task = spawn_ipc_server(
            home.join(".config/flydive/run/flydive.sock"),
            server.clone(),
        )
        .unwrap();
        let mut command = binary(home);
        command.arg("--config").arg(cfg).args(["daemon", "stop"]);
        if explicit {
            command
                .arg("--log-file")
                .arg(home.join("blocked/override.log"));
        }
        let out = checked(
            tokio::process::Command::from(command)
                .output()
                .await
                .unwrap(),
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).contains("stderr"),
            explicit
        );
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(server.cancellation_token().is_cancelled());
    }
}

#[test]
fn invalid_spec_is_sanitized() {
    let home = tempdir().unwrap();
    for args in [
        ["--log", "PRIVATE_CANARY=trace"],
        ["--log-format", PRIVATE],
        ["--log", "app=PRIVATE_CANARY"],
    ] {
        let out = binary(home.path())
            .args(args)
            .arg("usage")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty() && !String::from_utf8_lossy(&out.stderr).contains(PRIVATE));
    }
    let out = checked(
        binary(home.path())
            .env("RUST_LOG", "app=PRIVATE_CANARY")
            .args(["--log", "debug", "usage"])
            .output()
            .unwrap(),
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches("Invalid RUST_LOG").count(), 1);
    assert!(stderr.contains("logging_started") && !stderr.contains(PRIVATE));
    for field in [
        "level='PRIVATE_CANARY'",
        "max_file_bytes=4095",
        "file=''",
        "unknown=true",
    ] {
        let error = AppConfig::from_toml_str(&format!("[logging]\n{field}")).unwrap_err();
        assert!(!error.to_string().contains(PRIVATE));
    }
}

fn safe(value: &dyn std::fmt::Debug) {
    for text in [format!("{value:?}"), format!("{value:#?}")] {
        assert!(
            !text.contains(PRIVATE) && !text.contains("987654") && !text.contains("31415"),
            "{text}"
        );
        assert!(text.len() < 512, "{text}");
    }
}

fn uplink() -> UplinkConfig {
    UplinkConfig {
        kind: UplinkKind::Acp,
        enabled: true,
        executable: format!("missing-{PRIVATE}"),
        argv: vec![PRIVATE.into()],
    }
}

fn media() -> (
    flydive::surface::frame::LocalFrame,
    flydive::audio::AudioTapFrame,
) {
    use flydive::{
        audio::AudioTap,
        surface::{SurfaceBindingRef, frame::*},
    };
    let frame = LocalFrame {
        metadata: FrameMetadata {
            binding: SurfaceBindingRef {
                surface_id: 1,
                binding_generation: 1,
            },
            frame: FrameSequence {
                stream_generation: 1,
                sequence: 1,
            },
            bounds: desktop::Rect {
                x: 987654,
                y: 0,
                width: 1,
                height: 1,
            },
            width: 1,
            height: 1,
            layout_revision: 1,
            source_revision: 1,
            repeat_base: None,
        },
        format: FrameFormat::Rgb3,
        payload: Arc::from(PRIVATE.as_bytes()),
    };
    let tap = AudioTap::new();
    let rx = tap.subscribe(2);
    tap.try_push_mic(987654, &[31415; 320]);
    (frame, rx.try_recv().unwrap())
}

#[test]
fn debug_sensitive_types() {
    use flydive::{
        config::*, control::*, desktop::semantic::SemanticNode, desktop::*, subprocess::*,
    };
    let (frame, audio) = media();
    let bounds = frame.metadata.bounds;
    let window = WindowInfo {
        id: PRIVATE.into(),
        title: PRIVATE.into(),
        app: Some(PRIVATE.into()),
        editable: None,
        bounds: Some(bounds),
    };
    let observation = Observation {
        observation_id: 987654,
        captured_at: tokio::time::Instant::now(),
        bounds,
        frame: Arc::new(image::RgbaImage::new(20, 20)),
        monitors: vec![],
        active_window: Some(window.clone()),
        pointer: None,
    };
    let input = InputEvent {
        at: tokio::time::Instant::now(),
        server_time_ms: None,
        source: InputSource::Physical,
        kind: InputKind::Key {
            key: PRIVATE.into(),
            pressed: true,
        },
    };
    let node = SemanticNode {
        id: 1,
        parent: None,
        role: PRIVATE.into(),
        protected: false,
        name: Some(PRIVATE.into()),
        bounds: Some(bounds),
    };
    let snapshot = SemanticSnapshot {
        binding: frame.metadata.binding,
        sampled_mono_us: 1,
        topology_revision: 1,
        window: WindowIdentity::from(&window),
        nodes: vec![node.clone()],
        truncated: false,
    };
    let action = Action::Text(PRIVATE.into());
    let update = Update::Ready(action.clone());
    let resolved = ResolvedAction {
        observation_id: 987654,
        bounds,
        step: ResolvedStep::OpenUrl(PRIVATE.into()),
    };
    let held = HeldInputs {
        keys: vec![PRIVATE.into()],
        unresolved: vec![HeldInput::Key(PRIVATE.into())],
        ..Default::default()
    };
    let provider = ProviderConfig {
        kind: PRIVATE.into(),
        endpoint: Some(PRIVATE.into()),
        credential_name: Some(PRIVATE.into()),
        ..Default::default()
    };
    let mut app = AppConfig::default();
    app.providers.insert(PRIVATE.into(), provider.clone());
    let helper = HelperConfig {
        kind: HelperKind::ExternalSurface,
        program: PRIVATE.into(),
        args: vec![PRIVATE.into()],
        timeout: Duration::from_secs(1),
        max_input_bytes: 64,
        max_output_bytes: 64,
    };
    let external = ExternalSurfaceSettings {
        program: PRIVATE.into(),
        args: vec![PRIVATE.into()],
        allow_control: false,
        allow_text: false,
    };
    let values: &[&dyn std::fmt::Debug] = &[
        &observation,
        &window,
        &input,
        &input.kind,
        &node,
        &snapshot,
        &action,
        &update,
        &resolved.step,
        &resolved,
        &HeldKeys::One([PRIVATE.into()]),
        &held.unresolved[0],
        &held,
        &app,
        &provider,
        &uplink(),
        &helper,
        &ExternalPolicy {
            program: PRIVATE.into(),
            args: vec![PRIVATE.into()],
        },
        &external,
        &BrainInput::Text(PRIVATE.into()),
        &BrainEvent::TextDelta(PRIVATE.into()),
        &SpeechEvent::Partial(PRIVATE.into()),
        &Target::Query(PRIVATE.into()),
        &IpcRequest::PromptWithReport {
            text: PRIVATE.into(),
            nonce: uuid::Uuid::new_v4(),
        },
        &IpcResponse::Error {
            code: PRIVATE.into(),
            message: PRIVATE.into(),
        },
        &frame,
        &audio,
    ];
    assert_eq!(values.len(), 27);
    for value in values {
        safe(*value);
    }
    safe(&InputKind::Motion {
        dx: 987654.,
        dy: 987654.,
    });
    assert!(serde_json::to_string(&update).unwrap().contains(PRIVATE));
    assert_eq!(
        serde_json::from_str::<Update>(&serde_json::to_string(&update).unwrap()).unwrap(),
        update
    );
}

#[test]
fn credential_canaries() {
    let Some(log) = capture("credential_canaries", "debug", None, || {
        for prefix in [
            "sk-",
            "ghp_",
            "github_pat_",
            "AIza",
            "AKIA",
            "eyJ",
            "xoxb-",
            "Bearer ",
            "refresh_token=",
            "sig=",
        ] {
            let value = format!("{prefix}{PRIVATE}");
            tracing::warn!(target:"flydive::cli",value,"credential");
        }
    }) else {
        return;
    };
    assert_eq!(records(&log).len(), 10);
    assert!(!log.contains(PRIVATE) && log.contains("[redacted]"));
}

#[test]
fn header_and_url_canaries() {
    let Some(log) = capture("header_and_url_canaries", "trace", None, || {
        tracing::warn!(target:"flydive::models",authorization=PRIVATE,cookie=PRIVATE,
            endpoint="https://user:PRIVATE_CANARY@localhost/v1?api_key=PRIVATE_CANARY#PRIVATE_CANARY",
            header="X-API-Key: PRIVATE_CANARY\r\nProxy-Authorization: Basic PRIVATE_CANARY","request");
    }) else {
        return;
    };
    assert!(
        log.contains("https://localhost/v1") && !log.contains(PRIVATE) && !log.contains("user:")
    );
}

#[test]
fn path_canaries() {
    if std::env::var_os(CHILD).is_some() {
        let guard = install("warn", LogFormat::Text, None, 0);
        let home = std::env::home_dir().unwrap();
        let path = home.join("safe");
        tracing::warn!(target:"flydive::cli",path=%path.display(),
            unix=?BrainInput::Text("/home/PRIVATE_CANARY/config".into()),
            windows=?BrainInput::Text(r"C:\Users\PRIVATE_CANARY\config".into()),"paths");
        guard.shutdown();
        return;
    }
    let dir = tempdir().unwrap();
    let homes = [
        dir.path().to_owned(),
        #[cfg(unix)]
        PathBuf::from(r"C:\Users\PRIVATE_CANARY"),
    ];
    for home in homes {
        let log =
            String::from_utf8(checked(probe("path_canaries", &home).output().unwrap()).stderr)
                .unwrap();
        assert!(
            !log.contains(PRIVATE)
                && !log.contains(home.to_str().unwrap())
                && log.contains('~')
                && log.contains("safe"),
            "{log}"
        );
    }
}

#[test]
fn acp_launch_canaries() {
    let Some(log) = capture("acp_launch_canaries", "warn", None, || {
        let agent = flydive::daemon::uplink::from_config(&uplink()).unwrap();
        let error = current()
            .block_on(agent.prompt(PRIVATE.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }) else {
        return;
    };
    assert!(!log.contains(PRIVATE));
    let lines = records(&log);
    assert_eq!(lines.len(), 1);
    let fields = &lines[0]["fields"];
    assert_eq!(fields["message"], "acp_launch_failed");
    assert_eq!(fields["stage"], "spawn");
    assert_eq!(fields["kind"], "NotFound");
    #[cfg(unix)]
    assert!(fields["os_error"].is_number());
    #[cfg(windows)]
    assert!(fields["os_error"].is_null() || fields["os_error"].is_number());
}

#[test]
fn media_canaries() {
    let Some(log) = capture("media_canaries", "trace", None, || {
        let (frame, audio) = media();
        tracing::debug!(target:"flydive::audio",?frame,?audio,video=?BrainInput::Audio(vec![31415;12]),
            speech=?SpeechEvent::Audio(vec![31415;12]),"media");
    }) else {
        return;
    };
    assert!(!log.contains("31415") && !log.contains("987654") && !log.contains(PRIVATE));
    assert!(log.contains("LocalFrame") && log.contains("AudioTapFrame"));
}

#[test]
fn line_integrity() {
    if std::env::var_os(CHILD).is_some() {
        let format = std::env::var("FORMAT").unwrap().parse().unwrap();
        let guard = install("trace", format, None, 0);
        tracing::info!(target:"flydive::logging",value="abc\r\nFAKE\0\x1b[31m\x1b]0;evil\x07\u{0085}\u{2028}\u{2029}","one");
        tracing::info!(target:"flydive::logging",value="💡".repeat(512),"two");
        guard.shutdown();
        return;
    }
    let home = tempdir().unwrap();
    for format in ["text", "jsonl"] {
        let output = checked(
            probe("line_integrity", home.path())
                .env("FORMAT", format)
                .output()
                .unwrap(),
        );
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.ends_with('\n') && log.contains("one") && log.contains("two"));
        for line in log.lines() {
            assert!(line.len() < 4096 && !line.starts_with("FAKE"));
            assert!(
                !line
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            );
            if format == "jsonl" {
                assert!(serde_json::from_str::<Value>(line).is_ok());
            }
        }
    }
}

#[test]
fn legitimate_diagnostics_survive() {
    let Some(log) = capture("legitimate_diagnostics_survive", "info", None, || {
        tracing::info!(target:"flydive::control",keyboard=true,token_count=5415,authorization_required=false,
            os_error=5,http_status=400,rpc_code=-32602,elapsed_us=123456_u128,session_tag="a73fb77d", "admission");
    }) else {
        return;
    };
    let f = &records(&log)[0]["fields"];
    assert_eq!(f["token_count"], 5415);
    assert_eq!(f["http_status"], 400);
    assert_eq!(f["rpc_code"], -32602);
    assert_eq!(f["os_error"], 5);
    assert_eq!(f["elapsed_us"], 123456);
    assert_eq!(f["session_tag"], "a73fb77d");
    assert_eq!(f["keyboard"], true);
    assert_eq!(f["authorization_required"], false);
}

/// These runs use the real desktop. Someone at the machine takes over by
/// design, so repeat a run only when its own log proves that happened.
async fn provider(dev: bool, success: bool) -> (Output, String) {
    const ATTEMPTS: usize = 5;
    for _ in 0..ATTEMPTS {
        let (out, log, work) = provider_run(dev, success).await;
        let taken_over = records(&log).iter().any(|r| {
            r["fields"]["backend"] == "win32_low_level_hook"
                && r["fields"]["source"] == "physical"
                && r["fields"]["active_control"] == true
        });
        if !taken_over {
            match work {
                Some(Ok(())) => return (out, log),
                Some(Err(panic)) => std::panic::resume_unwind(panic),
                None => panic!("child exited before the provider replied: {out:?}"),
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    panic!("physical mouse or keyboard input interrupted all {ATTEMPTS} runs");
}

async fn provider_run(
    dev: bool,
    success: bool,
) -> (Output, String, Option<std::thread::Result<()>>) {
    #[cfg(target_os = "macos")]
    let _capture_guard = {
        use flydive::desktop::{DesktopBackend, MacDesktop};
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        static WARM: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
        let guard = LOCK.lock().await;
        WARM.get_or_init(|| async {
            if let Ok(desktop) = MacDesktop::new()
                && desktop.capabilities().capture
            {
                for _ in 0..2 {
                    if desktop.observe(Default::default()).await.is_ok() {
                        break;
                    }
                }
            }
        })
        .await;
        guard
    };
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let home = tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let file = config(
        home.path(),
        &format!(
            r#"
[routing]
brain="chat"
speech="disabled"
[providers.chat]
kind="openai-compat"
model="example"
endpoint="http://{}/PRIVATE_CANARY/v1"
"#,
            listener.local_addr().unwrap()
        ),
    );
    let log = home.path().join("logs.jsonl");
    let mut cmd = binary(home.path());
    cmd.args(["--log", "trace", "--log-format", "jsonl", "--log-file"])
        .arg(&log)
        .arg("--config")
        .arg(file)
        .args(["run", "--headless", "--text-only", "--prompt", PRIVATE]);
    if dev {
        cmd.arg("--dev");
    }
    let work = async {
        let mut stream = BufReader::new(listener.accept().await.unwrap().0);
        let mut size = None;
        loop {
            let mut field = String::new();
            assert!(stream.read_line(&mut field).await.unwrap() > 0);
            if field == "\r\n" {
                break;
            }
            if let Some(n) = field.to_lowercase().strip_prefix("content-length: ") {
                size = Some(n.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; size.unwrap()];
        stream.read_exact(&mut body).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains(PRIVATE));
        let response = if success {
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"result\"},\"finish_reason\":\"stop\"}]}\n\n"
        } else {
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"PRIVATE_CANARY\",\"message\":\"PRIVATE_CANARY\"}}"
        };
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let mut process = tokio::process::Command::from(cmd);
    let output = process.kill_on_drop(true).output();
    let work = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(work));
    let (out, work) = tokio::time::timeout(Duration::from_secs(10), async {
        let (mut output, mut work) = (std::pin::pin!(output), std::pin::pin!(work));
        tokio::select! {
            out = &mut output => {
                let grace = Duration::from_secs(1);
                (out, tokio::time::timeout(grace, &mut work).await.ok())
            }
            served = &mut work => (output.await, Some(served)),
        }
    })
    .await
    .unwrap();
    (out.unwrap(), fs::read_to_string(log).unwrap(), work)
}

#[tokio::test]
async fn provider_error_canaries() {
    let (out, log) = provider(false, false).await;
    assert_eq!(out.status.code(), Some(1));
    // The reason is there, without the provider's own words.
    assert!(
        log.contains(r#""reason":"Model transport failed: HTTP 400""#),
        "{log}"
    );
    assert!(
        !log.contains(PRIVATE) && !log.contains("127.0.0.1"),
        "{log}"
    );
    let lines = records(&log);
    let failed = lines
        .iter()
        .find(|r| r["fields"]["message"] == "command_failed")
        .expect("terminal failure");
    assert_eq!(failed["fields"]["http_status"], 400);
    assert_eq!(failed["target"], "flydive::control");
    assert!(failed["fields"]["session_tag"].is_string());
}

fn mcp(home: &Path, level: &str, format: &str) -> Output {
    let mut child = binary(home)
        .args(["mcp", "--headless", "--log", level, "--log-format", format])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize"}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
"#,
        )
        .unwrap();
    checked(child.wait_with_output().unwrap())
}

#[test]
fn mcp_stdout_is_identical() {
    let dir = tempdir().unwrap();
    let baseline = mcp(dir.path(), "warn", "text");
    let expected = records(std::str::from_utf8(&baseline.stdout).unwrap());
    assert_eq!(expected.len(), 2);
    assert!(expected[1]["result"]["tools"].is_array());
    for format in ["text", "jsonl"] {
        for level in ["warn", "debug", "trace"] {
            let out = mcp(dir.path(), level, format);
            assert_eq!(out.stdout, baseline.stdout);
            assert!(!String::from_utf8_lossy(&out.stderr).contains("[dev]"));
        }
    }
}

fn json(out: &Output) -> Value {
    assert_eq!(
        out.stdout.iter().filter(|&&b| b == b'\n').count(),
        1,
        "{out:?}"
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn management_json_is_single_result() {
    let home = tempdir().unwrap();
    for action in [&["usage"][..], &["history"], &["daemon", "logs"]] {
        let out = checked(
            binary(home.path())
                .args(["--json", "--log", "debug", "--log-format", "jsonl"])
                .args(action)
                .output()
                .unwrap(),
        );
        let result = json(&out);
        if action == ["daemon", "logs"] {
            assert_eq!(result, serde_json::json!({"logs":[]}));
        }
        assert!(String::from_utf8_lossy(&out.stderr).contains("logging_started"));
    }
    let bad = config(home.path(), "[logging]\nlevel='PRIVATE_CANARY'");
    let out = binary(home.path())
        .args(["daemon", "start", "--json", "--config"])
        .arg(bad)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(json(&out)["detail"]["stage"], "config");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(PRIVATE));
    let out = binary(home.path())
        .args(["daemon", "start", "--json", "--log-file"])
        .arg(home.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(json(&out)["detail"]["stage"], "logging");
}

#[test]
fn events_are_independent() {
    let Some(log) = capture("events_are_independent", "control=debug", None, || {
        current().block_on(async {
            let io = Arc::new(support::Harness::default());
            let mut cfg = support::config();
            cfg.session_events.enabled = true;
            let control = io.start_with_config(cfg).await;
            let reader = control.session_events().await.unwrap();
            use flydive::session_events::SessionEventStream;
            let before = reader.read_after(0);
            tracing::debug!(target:"flydive::control","only_operational");
            assert_eq!(before, reader.read_after(0));
            control.pause().await.unwrap();
            let events = reader.read_after(0);
            assert!(events.len() > before.len());
            assert!(
                !serde_json::to_string(&events)
                    .unwrap()
                    .contains("only_operational")
            );
            control.stop().await.unwrap();
        });
    }) else {
        return;
    };
    assert!(log.contains("only_operational"));
    assert!(!log.contains("session_id") && !log.contains("authority_revoked"));
}

#[tokio::test]
async fn dev_remains_explicit() {
    for dev in [false, true] {
        let (out, log) = provider(dev, true).await;
        let out = checked(out);
        assert_eq!(String::from_utf8_lossy(&out.stderr).contains("[dev]"), dev);
        assert!(!log.contains("[dev]") && !log.contains(PRIVATE));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "result");
    }
}

#[test]
fn print_config_ignores_logging() {
    let home = tempdir().unwrap();
    let file = home.path().join("unwanted.log");
    let mut cmd = binary(home.path());
    cmd.args([
        "mcp",
        "--print-config",
        "--headless",
        "--locale",
        "de",
        "--hud",
        "auto",
    ]);
    let before = checked(cmd.output().unwrap());
    let after = checked(
        cmd.args([
            "--log",
            "PRIVATE_CANARY=trace",
            "--log-format",
            "jsonl",
            "--log-file",
        ])
        .arg(&file)
        .env("RUST_LOG", "bad spec!")
        .output()
        .unwrap(),
    );
    assert_eq!(before.stdout, after.stdout);
    assert!(
        after.stderr.is_empty()
            && !file.exists()
            && fs::read_dir(home.path()).unwrap().next().is_none()
    );
}

fn rotate(name: &str, root: &Path) -> bool {
    if std::env::var_os(CHILD).is_some() {
        let path = PathBuf::from(std::env::var_os("LOG_PATH").unwrap());
        let lock = path.with_extension("lock");
        let guard = install("info", LogFormat::Jsonl, Some(path), 4096);
        for index in 0..115 {
            tracing::info!(target:"flydive::daemon",index,padding="ABCDEFGHIJKLMNOPQRSTUVWXYZ","rotation");
        }
        guard.shutdown();
        // Wait for the detached writer thread to finish rotating before the child exits.
        fs::File::open(lock).unwrap().lock().unwrap();
        return false;
    }
    checked(
        probe(name, root)
            .env("LOG_PATH", root.join("active"))
            .output()
            .unwrap(),
    );
    true
}

#[test]
fn rotation_is_bounded() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    if !rotate("rotation_is_bounded", root) {
        return;
    }
    for name in ["active", "active.1"] {
        let path = root.join(name);
        let size = path.metadata().unwrap().len();
        assert!((1..=4096).contains(&size));
        assert!(!records(&fs::read_to_string(&path).unwrap()).is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    assert!(!root.join("active.2").exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 3);
}

#[test]
fn tail_crosses_rotation() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    if !rotate("tail_crosses_rotation", home) {
        return;
    }
    let path = home.join("active");
    let active = fs::read_to_string(&path).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"partial")
        .unwrap();
    let lock = fs::File::open(home.join("active.lock")).unwrap();
    lock.try_lock().unwrap();
    let out = checked(
        binary(home)
            .args(["daemon", "logs", "--json", "--log-file"])
            .arg(&path)
            .output()
            .unwrap(),
    );
    let lines: Vec<String> = serde_json::from_value(json(&out)["logs"].clone()).unwrap();
    assert!(lines.len() > active.lines().count() && lines.len() <= 200);
    let indices: Vec<u64> = lines
        .iter()
        .map(|s| {
            serde_json::from_str::<Value>(s).unwrap()["fields"]["index"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(indices.last(), Some(&114));
    assert!(indices.windows(2).all(|w| w[1] == w[0] + 1));
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    for i in 0..250 {
        writeln!(writer, "{i}").unwrap();
    }
    drop(writer);
    let out = checked(
        binary(home)
            .args(["--log-file"])
            .arg(&path)
            .args(["daemon", "logs", "--json"])
            .output()
            .unwrap(),
    );
    let result = json(&out);
    assert_eq!(result["logs"].as_array().unwrap().len(), 200);
    assert_eq!(result["logs"][0], "50");
}

#[test]
fn diskless_creates_no_logs() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let cfg = config(
        home,
        "[logging]\nlevel='trace'\nfile='daemon.log'\nmax_file_bytes=0",
    );
    let log = home.join("none.log");
    checked(
        binary(home)
            .arg("--config")
            .arg(cfg)
            .arg("--log-file")
            .arg(&log)
            .arg("usage")
            .output()
            .unwrap(),
    );
    let out = checked(
        binary(home)
            .args(["daemon", "logs", "--log-file"])
            .arg(&log)
            .arg("--json")
            .output()
            .unwrap(),
    );
    assert_eq!(json(&out)["logs"], serde_json::json!([]));
    for path in [&log, &home.join(".config/flydive/run/daemon.log")] {
        assert!(!path.exists() && !path.with_extension("log.lock").exists());
    }
}

#[test]
fn full_queue_drops() {
    let Some(log) = capture("full_queue_drops", "trace", None, || {
        // Hold the worker's actual sink while filling the bounded queue.
        let _stall = io::stderr().lock();
        for i in 0..1024 {
            tracing::trace!(target:"flydive::logging",i,"queued");
        }
    }) else {
        return;
    };
    let lines = records(&log);
    let dropped = lines.iter().find(|r| r["name"] == "log_dropped").unwrap()["fields"]["count"]
        .as_u64()
        .unwrap();
    assert!(dropped >= 767);
    assert_eq!(lines.len() as u64 - 1 + dropped, 1024);
}

#[test]
fn shutdown_is_bounded() {
    if std::env::var_os(CHILD).is_some() {
        let guard = install("info", LogFormat::Text, None, 0);
        let stall = io::stderr().lock();
        tracing::info!(target:"flydive::cli","stalled");
        let started = Instant::now();
        guard.shutdown();
        let elapsed = started.elapsed();
        drop(stall);
        assert!(elapsed <= Duration::from_millis(1000), "{elapsed:?}");
        return;
    }
    let home = tempdir().unwrap();
    let normal = checked(
        binary(home.path())
            .args(["--log", "debug", "usage"])
            .output()
            .unwrap(),
    );
    assert!(String::from_utf8_lossy(&normal.stderr).contains("logging_started"));
    checked(probe("shutdown_is_bounded", home.path()).output().unwrap());
    #[cfg(target_os = "linux")]
    {
        use std::io::{BufRead, BufReader};
        let log = home.path().join("interrupt.log");
        let mut child = binary(home.path())
            .args(["mcp", "--headless", "--log", "debug", "--log-file"])
            .arg(&log)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // `wait` would close it, and the end of the input also ends the program.
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("tools"));
        assert!(
            Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(child.wait().unwrap().code(), Some(130));
        drop(stdin);
        assert!(fs::read_to_string(log).unwrap().contains("MCP ready"));
    }
}

#[test]
fn takeover_is_independent() {
    if std::env::var_os(CHILD).is_none() {
        for level in [LoggingSettings::default().level.as_str(), "control=debug"] {
            let dir = tempdir().unwrap();
            let path = dir.path().join("takeover.log");
            checked(
                probe("takeover_is_independent", dir.path())
                    .env("LOG_PATH", &path)
                    .env("LEVEL", level)
                    .output()
                    .unwrap(),
            );
            let log = fs::read_to_string(path).unwrap();
            assert!(!log.contains(PRIVATE) && !log.contains("987654"), "{log}");
            if level == "warn" {
                // Only why each request paused, in fixed codes.
                let lines = records(&log);
                assert_eq!(lines.len(), 2, "{log}");
                for (line, input) in lines.iter().zip(["keyboard", "motion"]) {
                    let f = &line["fields"];
                    assert_eq!(f["message"], "request_paused");
                    assert_eq!(f["cause"], "physical_takeover");
                    assert_eq!(f["input"], input);
                    assert_eq!(f["card"], "none");
                }
            } else {
                let lines = records(&log);
                let event = lines
                    .iter()
                    .find(|r| r["name"] == "takeover_settled")
                    .unwrap();
                let f = &event["fields"];
                assert_eq!(f["input_class"], "keyboard");
                assert_eq!(f["review_state"], "none");
                assert_eq!(f["release_state"], "known");
                assert_eq!(f["held_after"], 0);
                assert_eq!(f["active_control"], true);
                assert!(f["release_elapsed_us"].is_number() && f["session_tag"].is_string());
                let motion = lines
                    .iter()
                    .find(|r| {
                        r["name"] == "takeover_settled" && r["fields"]["input_class"] == "motion"
                    })
                    .expect("motion takeover after release");
                assert_eq!(motion["fields"]["threshold_exceeded"], true);
                let mut rejected = lines
                    .iter()
                    .filter(|r| r["fields"]["message"] == "observation_rejected");
                let rejection = rejected.next().expect("debug rejection");
                assert_eq!(rejection["target"], "flydive::control");
                assert_eq!(rejection["fields"]["stage"], "owner_reject");
                assert_eq!(rejection["fields"]["kind"], "stale_observation");
                assert_eq!(rejection["fields"]["from_brain"], false);
                assert!(rejected.next().is_none(), "protected input logged");
                assert!(!log.contains("release_reconciled") && !log.contains("omitted_fields"));
            }
        }
        return;
    }
    let path = PathBuf::from(std::env::var_os("LOG_PATH").unwrap());
    let guard = install(
        &std::env::var("LEVEL").unwrap(),
        LogFormat::Jsonl,
        Some(path.clone()),
        65536,
    );
    current().block_on(async {
        let io = Arc::new(support::Harness {
            entry: Some(desktop::TextEntryEvidence::Protected),
            ..Default::default()
        });
        let owner = io.start().await;
        let mut env = support::envelope(&owner.status().await.unwrap());
        env.observation_id = Some(987654);
        env.command_id = PRIVATE.into();
        for update in [
            Update::SemanticAction {
                intent: PRIVATE.into(),
                target: PRIVATE.into(),
                expected_effect: PRIVATE.into(),
            },
            Update::Ready(Action::Text(PRIVATE.into())),
            Update::SemanticAction {
                intent: "clipboard_paste".into(),
                target: PRIVATE.into(),
                expected_effect: PRIVATE.into(),
            },
        ] {
            assert!(matches!(
                owner.submit(env.clone(), update).await.unwrap(),
                control::ResultMsg::Nack { reason, .. } if reason == "Stale observation"
            ));
        }
        owner.command(PRIVATE.into()).await.unwrap();
        let token = io.brains.lock().unwrap()[0].0.cancellation_token.clone();
        io.trace.lock().unwrap().clear();
        let input_lock = io.actuator.lock().await;
        io.physical(InputKind::Key {
            key: PRIVATE.into(),
            pressed: true,
        });
        tokio::time::timeout(Duration::from_secs(2), token.cancelled())
            .await
            .unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("takeover_settled")
        );
        assert!(!io.trace.lock().unwrap().contains(&"release"));
        drop(input_lock);
        let status = owner.status().await.unwrap();
        assert!(io.trace.lock().unwrap().contains(&"release"));
        assert_eq!(
            status.pause_cause,
            Some(control::PauseCause::PhysicalTakeover)
        );
        assert!(!status.error_pause);
        owner.resume().await.unwrap();
        owner.command(PRIVATE.into()).await.unwrap();
        for _ in 0..2 {
            io.physical(InputKind::Motion {
                dx: 3.987654,
                dy: 0.,
            });
        }
        assert_eq!(
            owner.status().await.unwrap().pause_cause,
            Some(control::PauseCause::PhysicalTakeover)
        );
        owner.resume().await.unwrap();
        let current = support::envelope(&owner.status().await.unwrap());
        let protected = owner
            .submit(current, Update::Ready(Action::Text(PRIVATE.into())))
            .await
            .unwrap();
        assert!(matches!(protected, control::ResultMsg::Failed(reason) if reason == "protected_entry"));
        // Even an otherwise loggable refusal stays silent while entry is protected.
        let mut stale = support::envelope(&owner.status().await.unwrap());
        stale.observation_id = Some(987654);
        let rejected = owner
            .submit(stale, Update::Ready(Action::Wait(Duration::ZERO)))
            .await
            .unwrap();
        assert!(matches!(rejected, control::ResultMsg::Nack { reason, .. } if reason == "Stale observation"));
        owner.stop().await.unwrap();
    });
    guard.shutdown();
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    fs::File::open(lock).unwrap().lock().unwrap();
}

#[test]
fn run_keeps_a_private_log_file_by_default() {
    const NO_BRAIN: &str = "[routing]\nbrain='disabled'\nspeech='disabled'\n";
    let run = |home: &Path, settings: &str, extra: &[&str]| {
        let cfg = config(home, &format!("{NO_BRAIN}{settings}"));
        binary(home)
            .arg("--config")
            .arg(cfg)
            .args(["run", "--headless", "--text-only"])
            .args(extra)
            .output()
            .unwrap()
    };
    let dir = tempdir().unwrap();
    let home = dir.path();
    let log = home.join(".config/flydive/run/run.log");
    let out = run(home, "", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // At the default level the file names the build, once for each start.
    let text = fs::read_to_string(&log).unwrap();
    let build = format!("build={}", env!("FLYDIVE_BUILD"));
    assert!(
        text.contains("flydive_started") && text.contains(&build),
        "{text}"
    );
    assert!(!stderr.contains("flydive_started"), "{stderr}");
    let shown = stderr
        .lines()
        .find_map(|line| line.strip_prefix("Log file: "))
        .unwrap_or_else(|| panic!("no log path in {stderr}"));
    assert_eq!(
        fs::canonicalize(shown).unwrap(),
        fs::canonicalize(&log).unwrap()
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Log file"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Other commands, an explicit file and disabled files keep their meaning.
    for (settings, extra, file) in [
        (
            "[logging]\nfile='chosen.log'\n",
            &[][..],
            Some("chosen.log"),
        ),
        ("", &["--log-file", "flag.log"], Some("flag.log")),
        (
            "[logging]\nmax_file_bytes=0\n",
            &["--log", "app=debug"],
            None,
        ),
    ] {
        let dir = tempdir().unwrap();
        let out = run(dir.path(), settings, extra);
        let folder = dir.path().join(".config/flydive/run");
        assert!(!folder.join("run.log").exists());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.contains("Log file: "), file.is_some(), "{stderr}");
        if let Some(file) = file {
            assert!(folder.join(file).exists());
        } else {
            assert!(stderr.contains("logging_started"));
        }
    }
    let dir = tempdir().unwrap();
    checked(binary(dir.path()).arg("usage").output().unwrap());
    assert!(!dir.path().join(".config/flydive/run/run.log").exists());
}

#[test]
fn an_unusable_default_log_never_stops_run() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    // A folder in the place of the file cannot be opened as one.
    fs::create_dir_all(home.join(".config/flydive/run/run.log")).unwrap();
    let cfg = config(home, "[routing]\nbrain='disabled'\nspeech='disabled'\n");
    let run = |file: Option<&str>| {
        let mut cmd = binary(home);
        cmd.arg("--config").arg(&cfg).args([
            "--log",
            "app=debug",
            "run",
            "--headless",
            "--text-only",
        ]);
        if let Some(file) = file {
            cmd.args(["--log-file", file]);
        }
        String::from_utf8(cmd.output().unwrap().stderr).unwrap()
    };
    let stderr = run(None);
    assert!(stderr.contains("Using stderr") && stderr.contains("logging_started"));
    // The user chose this one, so its failure is still an error.
    let stderr = run(Some("run.log"));
    assert!(
        stderr.contains("Could not start the log writer"),
        "{stderr}"
    );
    assert!(!stderr.contains("logging_started"));
}

/// Each case submits one action that must fail, full of private text.
#[test]
fn failed_actions_are_explained_without_their_content() {
    use flydive::{
        control::{ControlHandle, ControlRuntime, GrantOwner},
        desktop::DesktopError,
        models::{Check, Ctx, ModelBundle, ModelError, NoopDecider, Verdict, Verify},
        telemetry::{TelemetryEvent, TelemetrySink},
    };
    struct Contradicting;
    impl Verify for Contradicting {
        fn assess(
            &self,
            _: Ctx,
            _: Check,
        ) -> futures::future::BoxFuture<'static, Result<Verdict, ModelError>> {
            Box::pin(async {
                Ok(Verdict::Contradicted {
                    reason: PRIVATE.into(),
                })
            })
        }
    }
    #[derive(Default)]
    struct History(std::sync::Mutex<Vec<String>>);
    impl TelemetrySink for History {
        fn record(&self, event: TelemetryEvent) -> io::Result<()> {
            if let TelemetryEvent::History(record) = event {
                self.0
                    .lock()
                    .unwrap()
                    .push(serde_json::to_string(&record).unwrap());
            }
            Ok(())
        }
    }

    const NAME: &str = "failed_actions_are_explained_without_their_content";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("actions.log");
        checked(
            probe(NAME, dir.path())
                .env("LOG_PATH", &path)
                .output()
                .unwrap(),
        );
        let log = fs::read_to_string(path).unwrap();
        assert!(!log.contains(PRIVATE), "{log}");
        let failed: Vec<Value> = records(&log)
            .into_iter()
            .filter(|r| r["fields"]["message"] == "action_failed")
            .collect();
        let seen: Vec<_> = failed
            .iter()
            .map(|r| {
                let f = &r["fields"];
                assert_eq!(r["level"], "WARN");
                assert_eq!(f["step"], 1);
                assert!(f["session_tag"].is_string() && f["turn"].is_number());
                assert!(!f["detail"].as_str().unwrap().is_empty());
                (
                    f["action"].as_str().unwrap().to_owned(),
                    f["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected = [
            ("text", "desktop_error"),
            ("click", "not_confirmed"),
            ("semantic_action", "unsupported"),
            ("key", "press_unconfirmed"),
            ("click", "stale_observation"),
        ]
        .map(|(a, r)| (a.to_owned(), r.to_owned()));
        assert_eq!(seen, expected, "{log}");
        // What was compared, and how long it took. The verdict's reason quotes
        // the screen, so only its kind is there.
        let checked: Vec<Value> = records(&log)
            .into_iter()
            .map(|r| r["fields"].clone())
            .filter(|f| f["message"] == "action_checked")
            .collect();
        let [check] = checked.as_slice() else {
            panic!("{log}")
        };
        assert_eq!(check["action"], "click");
        assert_eq!(check["step"], 1);
        assert_eq!(check["verdict"], "contradicted");
        assert_eq!(check["front_app_changed"], false);
        assert!(check["after"].as_u64() > check["before"].as_u64());
        assert!(check["capture_ms"].is_u64() && check["verify_ms"].is_u64());
        return;
    }
    let path = PathBuf::from(std::env::var_os("LOG_PATH").unwrap());
    let guard = install("warn,control=info", LogFormat::Jsonl, Some(path), 65536);
    current().block_on(async {
        let history = Arc::new(History::default());
        for update in [
            Update::Ready(Action::Text(PRIVATE.into())),
            Update::Ready(Action::Click {
                target: Target::Query(PRIVATE.into()),
                button: desktop::MouseButton::Left,
                count: 1,
            }),
            Update::SemanticAction {
                intent: PRIVATE.into(),
                target: PRIVATE.into(),
                expected_effect: PRIVATE.into(),
            },
            Update::Ready(Action::Key {
                chord: vec!["Tab".into()],
            }),
        ] {
            let io = Arc::new(support::Harness::default());
            *io.fail_apply.lock().unwrap() = match update {
                Update::Ready(Action::Text(_)) => {
                    Some(DesktopError::Backend(format!("{PRIVATE} device")))
                }
                Update::Ready(Action::Key { .. }) => Some(DesktopError::Unconfirmed),
                _ => None,
            };
            let owner = ControlHandle::start_with_runtime(
                support::config(),
                io.clone(),
                io.clone(),
                Some(io.clone()),
                ModelBundle {
                    decider: Arc::new(NoopDecider),
                    speech: io.clone(),
                    brain: io.clone(),
                    motor: io.clone(),
                    verify: Arc::new(Contradicting),
                    capabilities: Default::default(),
                },
                ControlRuntime {
                    telemetry: Some((history.clone(), "test".into(), "test".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let status = owner.status().await.unwrap();
            let _ = owner
                .submit_with_owner(GrantOwner::Mcp, support::envelope(&status), update)
                .await;
            owner.stop().await.unwrap();
        }
        // A model's action that is refused before it is admitted.
        let io = Arc::new(support::Harness::default());
        let owner = io.start().await;
        owner.command(PRIVATE.into()).await.unwrap();
        let brain = io.brains.lock().unwrap()[0].1.clone();
        let mut envelope = support::envelope(&owner.status().await.unwrap());
        envelope.observation_id = Some(987_654);
        brain
            .unbounded_send(BrainEvent::Update {
                envelope,
                update: Update::Ready(Action::Click {
                    target: Target::Query(PRIVATE.into()),
                    button: desktop::MouseButton::Left,
                    count: 1,
                }),
            })
            .unwrap();
        let refused = || {
            io.brain_inputs.lock().unwrap().iter().any(|input| {
                matches!(input, BrainInput::ToolResult { result, .. }
                    if matches!(result, control::ResultMsg::Nack { .. }))
            })
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            while !refused() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        owner.stop().await.unwrap();
        // The ledger writes from a blocking task.
        for _ in 0..200 {
            if history.0.lock().unwrap().len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let saved = history.0.lock().unwrap().join("\n");
        assert!(!saved.contains(PRIVATE), "{saved}");
        for reason in ["desktop_error", "not_confirmed", "press_unconfirmed"] {
            assert!(
                saved.contains(&format!("\"failure\":\"{reason}\"")),
                "{saved}"
            );
        }
    });
    guard.shutdown();
}

#[test]
fn pauses_and_rejected_approvals_are_logged_as_codes() {
    use flydive::desktop::InputKind;
    const NAME: &str = "pauses_and_rejected_approvals_are_logged_as_codes";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pauses.log");
        checked(
            probe(NAME, dir.path())
                .env("LOG_PATH", &path)
                .output()
                .unwrap(),
        );
        let log = fs::read_to_string(path).unwrap();
        assert!(!log.contains(PRIVATE), "{log}");
        let seen: Vec<_> = records(&log)
            .into_iter()
            .map(|r| r["fields"].clone())
            .filter(|f| f["message"] == "request_paused" || f["message"] == "approval_rejected")
            .map(|f| {
                let code = |name: &str| f[name].as_str().unwrap_or_default().to_owned();
                if f["message"] == "request_paused" {
                    [code("cause"), code("input"), code("card")]
                } else {
                    [code("action"), code("reason"), code("check")]
                }
            })
            .collect();
        let expected = [
            ["physical_takeover", "keyboard", "open"],
            ["key", "target_changed", "whole_screen"],
        ]
        .map(|codes| codes.map(str::to_owned));
        assert_eq!(seen[..2], expected, "{log}");
        let cards: Vec<_> = records(&log)
            .into_iter()
            .map(|r| r["fields"].clone())
            .filter(|f| f["message"] == "confirm_needed")
            .collect();
        assert_eq!(cards.len(), 2, "{log}");
        assert!(
            cards
                .iter()
                .all(|f| f["action"] == "key" && f["rule"] == "delete"),
            "{log}"
        );
        return;
    }
    let path = PathBuf::from(std::env::var_os("LOG_PATH").unwrap());
    let guard = install("warn", LogFormat::Jsonl, Some(path), 65536);
    current().block_on(async {
        for approve in [false, true] {
            let io = Arc::new(support::Harness::default());
            let owner = io.start().await;
            let status = owner.status().await.unwrap();
            let delete = Update::Ready(Action::Key {
                chord: vec!["Delete".into()],
            });
            owner
                .submit(support::envelope(&status), delete)
                .await
                .unwrap();
            if approve {
                let mut outcomes = owner.review_outcomes();
                io.pixel.store(255, std::sync::atomic::Ordering::Relaxed);
                io.confirm(io.last_review().review_id);
                let _ = outcomes.recv().await.unwrap();
            } else {
                io.physical(InputKind::Key {
                    key: PRIVATE.into(),
                    pressed: true,
                });
            }
            owner.status().await.unwrap();
            owner.stop().await.unwrap();
        }
    });
    guard.shutdown();
}
