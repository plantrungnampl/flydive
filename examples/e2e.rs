#[cfg(not(windows))]
fn main() {}
#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if let Some(code) = flydive::desktop::semantic::uia::try_run_helper() {
        return code;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(win::run());
    std::process::ExitCode::SUCCESS
}
#[cfg(windows)]
mod win {
    use flydive::{desktop::*, overlay::*};
    use std::{
        process::Command,
        sync::{Arc, Mutex, atomic::*},
        time::{Duration, Instant},
    };
    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        unsafe { (*(l as *mut Vec<usize>)).push(h as usize) };
        1
    }
    fn tops() -> Vec<usize> {
        let mut v = Vec::new();
        unsafe { EnumWindows(Some(each), &raw mut v as LPARAM) };
        v
    }
    fn kids(h: usize) -> Vec<usize> {
        let mut v = Vec::new();
        unsafe { EnumChildWindows(h as HWND, Some(each), &raw mut v as LPARAM) };
        v
    }
    fn s(f: impl Fn(*mut u16, i32) -> i32) -> String {
        let mut b = [0u16; 1000];
        let n = f(b.as_mut_ptr(), 1000);
        String::from_utf16_lossy(&b[..n as usize])
    }
    fn title(h: usize) -> String {
        s(|p, n| unsafe { GetWindowTextW(h as HWND, p, n) })
    }
    fn class(h: usize) -> String {
        s(|p, n| unsafe { GetClassNameW(h as HWND, p, n) })
    }
    async fn wait(f: impl Fn(usize) -> bool) -> usize {
        for _ in 0..100 {
            if let Some(h) = tops()
                .into_iter()
                .find(|h| unsafe { IsWindowVisible(*h as HWND) } != 0 && f(*h))
            {
                return h;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        panic!("no window")
    }
    fn cur() -> (i32, i32) {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    }
    fn origin(h: usize) -> (i32, i32) {
        let mut p = POINT::default();
        unsafe { ClientToScreen(h as HWND, &mut p) };
        (p.x, p.y)
    }
    fn front(h: usize) {
        unsafe {
            keybd_event(0x12, 0, 0, 0);
            keybd_event(0x12, 0, 2, 0);
            SetForegroundWindow(h as HWND)
        };
    }
    struct T {
        d: Arc<dyn DesktopBackend>,
        path: Arc<Mutex<Vec<(i32, i32)>>>,
    }
    impl T {
        async fn go(
            &self,
            what: &str,
            h: usize,
            p: impl FnOnce(&dyn Fn(i32, i32) -> NormPoint) -> Primitive,
        ) {
            unsafe { SetCursorPos(900, 700) };
            tokio::time::sleep(Duration::from_millis(120)).await;
            self.path.lock().unwrap().clear();
            let f = self.d.observe(CaptureRequest::default()).await.unwrap();
            let p = p(&|x, y| NormPoint::from_pixel(f.bounds, x, y).unwrap());
            let t = Instant::now();
            let r = self
                .d
                .apply(f.observation_id, p, CancellationToken::new())
                .await;
            let took = t.elapsed().as_millis();
            tokio::time::sleep(Duration::from_millis(450)).await;
            let path = self.path.lock().unwrap().clone();
            let after = self.d.observe(CaptureRequest::default()).await.unwrap();
            let changed = f
                .frame
                .pixels()
                .zip(after.frame.pixels())
                .filter(|(a, b)| a != b)
                .count();
            println!(
                "  {what:<9} {took}ms {} moved{:?} end{:?} fg={} px={changed} :: {}",
                if let Err(e) = r {
                    e.to_string()
                } else {
                    "ok".into()
                },
                path.iter().take(4).collect::<Vec<_>>(),
                cur(),
                unsafe { GetForegroundWindow() } as usize == h,
                title(h)
            );
        }
    }
    fn click(p: NormPoint, button: MouseButton, count: u8) -> Primitive {
        Primitive::Click {
            point: p,
            button,
            count,
        }
    }
    pub async fn run() {
        use MouseButton::*;
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let path: Arc<Mutex<Vec<(i32, i32)>>> = Default::default();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (path, stop) = (path.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut l = cur();
                while !stop.load(Ordering::Relaxed) {
                    let n = cur();
                    if n != l {
                        path.lock().unwrap().push(n);
                        l = n;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
        }
        let hud = NativeOverlay::new().unwrap();
        println!("=== setup");
        println!("exclusion {:?}", hud.hud_diagnostics());
        let d = platform_desktop_with_settings(&Default::default()).unwrap();
        let t = T { d, path };
        let bounds = t.d.observe(CaptureRequest::default()).await.unwrap().bounds;
        hud.present(Scene {
            revision: 1,
            bounds,
            pill: PillState::Running,
            shapes: vec![],
        })
        .await
        .unwrap();
        println!("exclusion {:?}", hud.hud_diagnostics());
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let here = std::env::current_dir().unwrap();
        let app = |url: &str, prof: &str, size: &str| {
            Command::new(chrome)
                .args([
                    format!("--app={url}"),
                    format!("--user-data-dir={}\\{prof}", here.display()),
                    "--no-first-run".into(),
                    "--no-default-browser-check".into(),
                    "--window-position=0,0".into(),
                    format!("--window-size={size}"),
                ])
                .spawn()
                .unwrap();
        };
        app("https://excalidraw.com", "pb", "1020,740");
        let ex =
            wait(|h| class(h).starts_with("Chrome_Widget") && title(h).contains("xcalidraw")).await;
        app(
            &format!(
                "file:///{}/probe/page.html",
                here.display().to_string().replace('\\', "/")
            ),
            "pa",
            "520,620",
        );
        let ch = wait(|h| class(h).starts_with("Chrome_Widget") && title(h) == "page").await;
        let exe = here.join("out/probe.exe");
        println!("=== chrome");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        front(ch);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let o = origin(
            kids(ch)
                .into_iter()
                .find(|k| class(*k) == "Chrome_RenderWidgetHostHWND")
                .unwrap(),
        );
        t.go("click", ch, |p| click(p(o.0 + 100, o.1 + 100), Left, 1))
            .await;
        t.go("double", ch, |p| click(p(o.0 + 150, o.1 + 150), Left, 2))
            .await;
        t.go("right", ch, |p| click(p(o.0 + 200, o.1 + 60), Right, 1))
            .await;
        t.go("escape", ch, |_| Primitive::Key {
            chord: vec!["Escape".into()],
        })
        .await;
        t.go("drag", ch, |p| Primitive::Drag {
            from: p(o.0 + 40, o.1 + 200),
            to: p(o.0 + 240, o.1 + 260),
            button: Left,
        })
        .await;
        t.go("button", ch, |p| click(p(o.0 + 390, o.1 + 50), Left, 1))
            .await;
        t.go("textsel", ch, |p| Primitive::Drag {
            from: p(o.0 + 325, o.1 + 125),
            to: p(o.0 + 440, o.1 + 128),
            button: Left,
        })
        .await;
        t.go("input", ch, |p| click(p(o.0 + 380, o.1 + 232), Left, 1))
            .await;
        t.go("type", ch, |_| Primitive::Text("abc".into())).await;
        t.go("wheel", ch, |p| Primitive::Scroll {
            target: p(o.0 + 100, o.1 + 400),
            delta: -2,
        })
        .await;
        for h in tops() {
            if class(h) == "FlyDive.Layer" {
                let mut r = RECT::default();
                unsafe { GetWindowRect(h as HWND, &mut r) };
                println!(
                    "  layer visible={} {},{},{},{}",
                    unsafe { IsWindowVisible(h as HWND) },
                    r.left,
                    r.top,
                    r.right,
                    r.bottom
                );
            }
        }
        println!("=== wpf");
        Command::new(&exe).arg("wpf").spawn().unwrap();
        let w = wait(|h| title(h).starts_with("WPF")).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        front(w);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let o = origin(w);
        t.go("button", w, |p| click(p(o.0 + 390, o.1 + 50), Left, 1))
            .await;
        t.go("canvas", w, |p| click(p(o.0 + 100, o.1 + 100), Left, 1))
            .await;
        t.go("double", w, |p| click(p(o.0 + 150, o.1 + 150), Left, 2))
            .await;
        t.go("drag", w, |p| Primitive::Drag {
            from: p(o.0 + 40, o.1 + 200),
            to: p(o.0 + 240, o.1 + 260),
            button: Left,
        })
        .await;
        t.go("input", w, |p| click(p(o.0 + 380, o.1 + 232), Left, 1))
            .await;
        t.go("wheel", w, |p| Primitive::Scroll {
            target: p(o.0 + 100, o.1 + 400),
            delta: -2,
        })
        .await;
        println!("=== winforms");
        front(ch);
        tokio::time::sleep(Duration::from_millis(300)).await;
        Command::new(&exe).arg("wf").spawn().unwrap();
        let f = wait(|h| title(h).starts_with("WF")).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        unsafe { SetWindowPos(f as HWND, std::ptr::null_mut(), 480, 0, 0, 0, SWP_NOSIZE) };
        front(ch);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let o = origin(f);
        println!(
            "  chrome in front: {}",
            unsafe { GetForegroundWindow() } as usize == ch
        );
        unsafe {
            SetWindowPos(
                f as HWND,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            )
        };
        t.go("behind", f, |p| click(p(o.0 + 390, o.1 + 50), Left, 1))
            .await;
        t.go("double", f, |p| click(p(o.0 + 150, o.1 + 150), Left, 2))
            .await;
        t.go("drag", f, |p| Primitive::Drag {
            from: p(o.0 + 40, o.1 + 200),
            to: p(o.0 + 240, o.1 + 260),
            button: Left,
        })
        .await;
        t.go("input", f, |p| click(p(o.0 + 380, o.1 + 232), Left, 1))
            .await;
        let mut r = RECT::default();
        unsafe { GetWindowRect(f as HWND, &mut r) };
        t.go("close", f, |p| click(p(r.right - 30, r.top + 14), Left, 1))
            .await;
        println!("  closed: {}", unsafe { IsWindow(f as HWND) } == 0);
        println!("=== excalidraw");
        for k in [w, ch] {
            unsafe { PostMessageW(k as HWND, WM_CLOSE, 0, 0) };
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        front(ex);
        tokio::time::sleep(Duration::from_millis(600)).await;
        t.go("canvas", ex, |p| click(p(500, 690), Left, 1)).await;
        t.go("tool r", ex, |_| Primitive::Key {
            chord: vec!["r".into()],
        })
        .await;
        t.go("draw", ex, |p| Primitive::Drag {
            from: p(420, 300),
            to: p(620, 440),
            button: Left,
        })
        .await;
        t.go("tool o", ex, |_| Primitive::Key {
            chord: vec!["o".into()],
        })
        .await;
        t.go("draw 2", ex, |p| Primitive::Drag {
            from: p(680, 300),
            to: p(860, 440),
            button: Left,
        })
        .await;
        stop.store(true, Ordering::Relaxed);
    }
}
