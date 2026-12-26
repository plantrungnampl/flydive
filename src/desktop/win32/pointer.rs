//! A pointer of our own. Clicks go to the window as mouse messages, so the
//! user's pointer stays where it is. Windows that read the system pointer
//! instead borrow it for one press, and it goes back afterwards.

use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_WINDOW_HANDLE, HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, IsWindowEnabled, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
        },
        WindowsAndMessaging::*,
    },
};

use super::{
    DesktopError, MouseButton, PhysicalPixels, backend, focus, input,
    win32_plan::{self, MouseInput},
    window_class,
};

/// Draws our pointer. The HUD sets it while it has a window for the picture.
pub(crate) type DrawPointer = Arc<dyn Fn((i32, i32)) + Send + Sync>;
pub(crate) static DRAW_POINTER: Mutex<Option<DrawPointer>> = Mutex::new(None);

const REPLY_MS: u32 = 100;
const FOREGROUND_WAIT: Duration = Duration::from_millis(150);
/// A drop reads the system pointer shortly after the button goes up.
const RETURN_DELAY: Duration = Duration::from_millis(80);

#[derive(Clone, Copy)]
enum Route {
    Messages(usize),
    /// A title bar button. Its messages would wait for the system pointer.
    Command {
        window: usize,
        command: u32,
    },
    System,
    /// Our own HUD ignores our input.
    Nothing,
}

struct Press {
    button: MouseButton,
    route: Route,
}

struct Borrowed {
    home: (i32, i32),
    at: (i32, i32),
}

#[derive(Default)]
struct State {
    at: Option<(i32, i32)>,
    press: Option<Press>,
    click: u8,
    borrowed: Option<Borrowed>,
    /// Counts loans, so that a new one cancels a return that still waits.
    loans: u64,
}

#[derive(Default)]
pub(super) struct Pointer(Arc<Mutex<State>>);

struct Under {
    hit: HWND,
    root: HWND,
    input: MouseInput,
}

fn under((x, y): (i32, i32)) -> Option<Under> {
    let hit = unsafe { WindowFromPoint(POINT { x, y }) };
    if hit.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    let class = |window| window_class(window).unwrap_or_default();
    Some(Under {
        hit,
        root,
        input: win32_plan::mouse_input(&class(hit), &class(root)),
    })
}

fn ask(window: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    let mut reply = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            window,
            message,
            wp,
            lp,
            SMTO_ABORTIFHUNG,
            REPLY_MS,
            &mut reply,
        )
    };
    (ok != 0).then_some(reply as isize)
}

fn pair(low: i32, high: i32) -> isize {
    (((high as u32) << 16) | (low as u32 & 0xffff)) as i32 as isize
}

fn held(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}

fn key_state(button: Option<MouseButton>) -> u32 {
    const MK_LBUTTON: u32 = 0x01;
    const MK_RBUTTON: u32 = 0x02;
    const MK_SHIFT: u32 = 0x04;
    const MK_CONTROL: u32 = 0x08;
    const MK_MBUTTON: u32 = 0x10;
    let mut state = match button {
        Some(MouseButton::Left) => MK_LBUTTON,
        Some(MouseButton::Right) => MK_RBUTTON,
        Some(MouseButton::Middle) => MK_MBUTTON,
        None => 0,
    };
    if held(VK_SHIFT) {
        state |= MK_SHIFT;
    }
    if held(VK_CONTROL) {
        state |= MK_CONTROL;
    }
    state
}

/// Queue a mouse message, with the point in the window's own coordinates.
fn post(
    window: HWND,
    message: u32,
    (x, y): (i32, i32),
    button: Option<MouseButton>,
) -> io::Result<()> {
    let mut point = POINT { x, y };
    if unsafe { ScreenToClient(window, &mut point) } == 0
        || unsafe {
            PostMessageW(
                window,
                message,
                key_state(button) as WPARAM,
                pair(point.x, point.y),
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A real press activates the window first. False when Windows refuses.
fn activate(target: &Under, message: u32) -> bool {
    // An open menu belongs to a window that must stay active.
    if window_class(target.root).as_deref() == Some("#32768")
        || unsafe { GetWindowLongW(target.root, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE != 0
        || unsafe { GetForegroundWindow() } == target.root
    {
        return true;
    }
    let Some(answer) = ask(
        target.hit,
        WM_MOUSEACTIVATE,
        target.root as WPARAM,
        pair(HTCLIENT as i32, message as i32),
    ) else {
        return false;
    };
    if [MA_NOACTIVATE, MA_NOACTIVATEANDEAT].contains(&(answer as u32)) {
        return true;
    }
    unsafe { SetForegroundWindow(target.root) };
    let deadline = Instant::now() + FOREGROUND_WAIT;
    loop {
        if unsafe { GetForegroundWindow() } == target.root {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn route(target: &Under, point: (i32, i32), button: MouseButton, click: bool) -> Route {
    if focus::process_id(target.root) == Some(std::process::id())
        && unsafe { !GetPropW(target.root, super::PILL_PROPERTY).is_null() }
    {
        return Route::Nothing;
    }
    // Windows gives a disabled window no input, for example behind a dialog.
    if unsafe { IsWindowEnabled(target.root) == 0 || IsWindowEnabled(target.hit) == 0 } {
        return Route::System;
    }
    let part = ask(target.hit, WM_NCHITTEST, 0, pair(point.0, point.1));
    if button == MouseButton::Left && click {
        let command = match part.map(|part| part as u32) {
            Some(HTCLOSE) => Some(SC_CLOSE),
            Some(HTMINBUTTON) => Some(SC_MINIMIZE),
            Some(HTMAXBUTTON) if unsafe { IsZoomed(target.root) } != 0 => Some(SC_RESTORE),
            Some(HTMAXBUTTON) => Some(SC_MAXIMIZE),
            _ => None,
        };
        if let Some(command) = command {
            return Route::Command {
                window: target.root as usize,
                command,
            };
        }
    }
    let class = window_class(target.hit).unwrap_or_default();
    let message = win32_plan::button_message(button, true, false);
    if part == Some(HTCLIENT as isize)
        && target.input == MouseInput::Messages
        && (click || win32_plan::drags_by_message(&class))
        && activate(target, message)
    {
        return Route::Messages(target.hit as usize);
    }
    Route::System
}

impl State {
    fn borrow(&mut self, (x, y): (i32, i32)) -> Result<(), DesktopError> {
        self.loans += 1;
        if self.borrowed.is_none() {
            let pixels = PhysicalPixels::enter().map_err(backend)?;
            let home = pixels.cursor().map_err(backend)?;
            self.borrowed = Some(Borrowed {
                home: (home.x, home.y),
                at: (x, y),
            });
        }
        input::move_to(x, y)?;
        if let Some(borrowed) = &mut self.borrowed {
            borrowed.at = (x, y);
        }
        Ok(())
    }

    fn give_back(&mut self) {
        let Some(borrowed) = self.borrowed.take() else {
            return;
        };
        let here = PhysicalPixels::enter().and_then(|pixels| pixels.cursor());
        // The user may have taken the mouse in the meantime.
        if here.is_ok_and(|here| (here.x, here.y) == borrowed.at) {
            let _ = input::move_to(borrowed.home.0, borrowed.home.1);
        }
    }

    fn down(&mut self, button: MouseButton) -> Result<(), DesktopError> {
        let point = self.at.ok_or(DesktopError::StaleObservation(0))?;
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        let click = self.click > 0;
        let target = under(point);
        let route = target
            .as_ref()
            .map_or(Route::System, |target| route(target, point, button, click));
        // Known before anything goes out, so that a failure is still released.
        self.press = Some(Press { button, route });
        match route {
            Route::Messages(window) => {
                let window = window as HWND;
                if self.click <= 1 {
                    post(window, WM_MOUSEMOVE, point, None).map_err(backend)?;
                }
                let twice = self.click.is_multiple_of(2)
                    && self.click > 0
                    && unsafe { GetClassLongW(window, GCL_STYLE) } & CS_DBLCLKS != 0;
                post(
                    window,
                    win32_plan::button_message(button, true, twice),
                    point,
                    Some(button),
                )
                .map_err(backend)
            }
            Route::System => {
                self.borrow(point)?;
                input::button(button, true)
            }
            Route::Command { .. } | Route::Nothing => Ok(()),
        }
    }

    fn up(&mut self, button: MouseButton) -> Result<(), DesktopError> {
        let Some(press) = self.press.as_ref().filter(|press| press.button == button) else {
            return Ok(());
        };
        let point = self.at.unwrap_or_default();
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        match press.route {
            Route::Messages(window) => {
                let message = win32_plan::button_message(button, false, false);
                match post(window as HWND, message, point, None) {
                    // The press closed the window.
                    Err(error)
                        if error.raw_os_error() != Some(ERROR_INVALID_WINDOW_HANDLE as i32) =>
                    {
                        return Err(backend(error));
                    }
                    _ => {}
                }
            }
            Route::Command { window, command } => {
                if unsafe {
                    PostMessageW(
                        window as HWND,
                        WM_SYSCOMMAND,
                        command as WPARAM,
                        pair(point.0, point.1),
                    )
                } == 0
                {
                    let error = io::Error::last_os_error();
                    self.press = None;
                    return Err(backend(error));
                }
            }
            Route::System => input::button(button, false)?,
            Route::Nothing => {}
        }
        self.press = None;
        Ok(())
    }
}

impl Pointer {
    fn return_later(&self, state: &State) {
        if state.borrowed.is_none() || state.press.is_some() {
            return;
        }
        let (shared, loan) = (self.0.clone(), state.loans);
        std::thread::spawn(move || {
            std::thread::sleep(RETURN_DELAY);
            let mut state = shared.lock().unwrap();
            if state.loans == loan && state.press.is_none() {
                state.give_back();
            }
        });
    }

    /// Our position and buttons. None before the first move.
    pub(super) fn position(&self) -> Option<(i32, i32, bool, bool)> {
        let state = self.0.lock().unwrap();
        let (x, y) = state.at?;
        let held = |button| state.press.as_ref().is_some_and(|p| p.button == button);
        Some((x, y, held(MouseButton::Left), held(MouseButton::Right)))
    }

    /// Whether moving the mouse now would disturb what we do.
    pub(super) fn shares_mouse(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.press.is_some() || state.borrowed.is_some()
    }

    pub(super) fn click_count(&self, count: u8) {
        self.0.lock().unwrap().click = count;
    }

    pub(super) fn move_to(&self, point: (i32, i32)) -> Result<(), DesktopError> {
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        let mut state = self.0.lock().unwrap();
        state.at = Some(point);
        if let Some(draw) = DRAW_POINTER.lock().unwrap().clone() {
            draw(point);
        }
        match state
            .press
            .as_ref()
            .map(|press| (press.button, press.route))
        {
            Some((button, Route::Messages(window))) => {
                post(window as HWND, WM_MOUSEMOVE, point, Some(button)).map_err(backend)
            }
            Some((_, Route::System)) => state.borrow(point),
            Some(_) => Ok(()),
            None => {
                // Hovering is a courtesy. The press checks its target itself.
                if let Some(target) = under(point)
                    && target.input == MouseInput::Messages
                {
                    let _ = post(target.hit, WM_MOUSEMOVE, point, None);
                }
                Ok(())
            }
        }
    }

    pub(super) fn button(&self, button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
        let mut state = self.0.lock().unwrap();
        let result = if pressed {
            state.down(button)
        } else {
            state.up(button)
        };
        self.return_later(&state);
        result
    }

    pub(super) fn wheel(&self, delta: i32) -> Result<(), DesktopError> {
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        let mut state = self.0.lock().unwrap();
        let point = state.at.ok_or(DesktopError::StaleObservation(0))?;
        if let Some(target) = under(point)
            && target.input == MouseInput::Messages
        {
            let turn = pair(key_state(None) as i32, delta * WHEEL_DELTA as i32);
            // Unlike the other mouse messages, this one has a screen point.
            let sent = unsafe {
                PostMessageW(
                    target.hit,
                    WM_MOUSEWHEEL,
                    turn as WPARAM,
                    pair(point.0, point.1),
                )
            };
            return if sent == 0 {
                Err(backend(io::Error::last_os_error()))
            } else {
                Ok(())
            };
        }
        let result = state.borrow(point).and_then(|()| input::wheel(delta));
        self.return_later(&state);
        result
    }

    /// The window at the point, if its controls can be pressed through UI
    /// Automation and it needs no activation first.
    pub(super) fn pressable(&self, point: (i32, i32)) -> Option<usize> {
        let _pixels = PhysicalPixels::enter().ok()?;
        let target = under(point)?;
        let ready = match target.input {
            MouseInput::Shell => true,
            MouseInput::Automation => target.root == unsafe { GetForegroundWindow() },
            MouseInput::Messages | MouseInput::System => false,
        };
        // A modifier changes what a click means. Automation cannot say so.
        (ready
            && ![VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN]
                .into_iter()
                .any(held))
        .then_some(target.root as usize)
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.loans += 1;
            state.give_back();
        }
    }
}
