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
    /// Our own HUD, or a click that the window eats.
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
    /// Where the picture is. It is ahead of `at` on the way to a target.
    drawn: Option<(i32, i32)>,
    /// Every button that is down, the first press first.
    presses: Vec<Press>,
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

fn key_state(presses: &[Press]) -> u32 {
    const MK_LBUTTON: u32 = 0x01;
    const MK_RBUTTON: u32 = 0x02;
    const MK_SHIFT: u32 = 0x04;
    const MK_CONTROL: u32 = 0x08;
    const MK_MBUTTON: u32 = 0x10;
    let mut state = 0;
    for press in presses {
        state |= match press.button {
            MouseButton::Left => MK_LBUTTON,
            MouseButton::Right => MK_RBUTTON,
            MouseButton::Middle => MK_MBUTTON,
        };
    }
    if held(VK_SHIFT) {
        state |= MK_SHIFT;
    }
    if held(VK_CONTROL) {
        state |= MK_CONTROL;
    }
    state
}

/// Queue a mouse message, with the point in the window's own coordinates.
fn post(window: HWND, message: u32, (x, y): (i32, i32), presses: &[Press]) -> io::Result<()> {
    let mut point = POINT { x, y };
    if unsafe { ScreenToClient(window, &mut point) } == 0
        || unsafe {
            PostMessageW(
                window,
                message,
                key_state(presses) as WPARAM,
                pair(point.x, point.y),
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What a press does to the window before the button message.
enum Activation {
    Ready,
    /// The window wants the click only to bring it to the front.
    Eaten,
    Refused,
}

/// A real press activates the window first.
fn activate(target: &Under, message: u32) -> Activation {
    // An open menu belongs to a window that must stay active.
    if window_class(target.root).as_deref() == Some("#32768")
        || unsafe { GetWindowLongW(target.root, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE != 0
        || unsafe { GetForegroundWindow() } == target.root
    {
        return Activation::Ready;
    }
    let Some(answer) = ask(
        target.hit,
        WM_MOUSEACTIVATE,
        target.root as WPARAM,
        pair(HTCLIENT as i32, message as i32),
    ) else {
        return Activation::Refused;
    };
    let ready = match answer as u32 {
        MA_NOACTIVATE => return Activation::Ready,
        MA_NOACTIVATEANDEAT => return Activation::Eaten,
        MA_ACTIVATEANDEAT => Activation::Eaten,
        _ => Activation::Ready,
    };
    unsafe { SetForegroundWindow(target.root) };
    let deadline = Instant::now() + FOREGROUND_WAIT;
    loop {
        if unsafe { GetForegroundWindow() } == target.root {
            return ready;
        }
        if Instant::now() >= deadline {
            return Activation::Refused;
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
    {
        match activate(target, message) {
            Activation::Ready => return Route::Messages(target.hit as usize),
            Activation::Eaten => return Route::Nothing,
            Activation::Refused => {}
        }
    }
    Route::System
}

impl State {
    fn draw(&mut self, point: (i32, i32)) {
        self.drawn = Some(point);
        if let Some(draw) = DRAW_POINTER.lock().unwrap().clone() {
            draw(point);
        }
    }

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
        self.presses.push(Press { button, route });
        match route {
            Route::Messages(window) => {
                let window = window as HWND;
                if self.click <= 1 {
                    let before = &self.presses[..self.presses.len() - 1];
                    post(window, WM_MOUSEMOVE, point, before).map_err(backend)?;
                }
                let twice = self.click.is_multiple_of(2)
                    && self.click > 0
                    && unsafe { GetClassLongW(window, GCL_STYLE) } & CS_DBLCLKS != 0;
                post(
                    window,
                    win32_plan::button_message(button, true, twice),
                    point,
                    &self.presses,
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
        let Some(index) = self.presses.iter().position(|p| p.button == button) else {
            return Ok(());
        };
        // Put back when the release fails, so that it can be tried again.
        let press = self.presses.remove(index);
        let result = self.release(&press);
        if result.is_err() && !matches!(press.route, Route::Command { .. }) {
            self.presses.insert(index, press);
        }
        result
    }

    fn release(&self, press: &Press) -> Result<(), DesktopError> {
        let point = self.at.unwrap_or_default();
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        match press.route {
            Route::Messages(window) => {
                let message = win32_plan::button_message(press.button, false, false);
                match post(window as HWND, message, point, &self.presses) {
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
                    return Err(backend(io::Error::last_os_error()));
                }
            }
            Route::System => input::button(press.button, false)?,
            Route::Nothing => {}
        }
        Ok(())
    }
}

impl Pointer {
    fn return_later(&self, state: &State) {
        if state.borrowed.is_none() || !state.presses.is_empty() {
            return;
        }
        let (shared, loan) = (self.0.clone(), state.loans);
        std::thread::spawn(move || {
            std::thread::sleep(RETURN_DELAY);
            let mut state = shared.lock().unwrap();
            if state.loans == loan && state.presses.is_empty() {
                state.give_back();
            }
        });
    }

    /// Our position and buttons. None before the first move.
    pub(super) fn position(&self) -> Option<(i32, i32, bool, bool)> {
        let state = self.0.lock().unwrap();
        let (x, y) = state.at?;
        let held = |button| state.presses.iter().any(|p| p.button == button);
        Some((x, y, held(MouseButton::Left), held(MouseButton::Right)))
    }

    /// Where the picture is. None before it is first shown.
    pub(super) fn drawn(&self) -> Option<(i32, i32)> {
        self.0.lock().unwrap().drawn
    }

    /// Move the picture alone. No window gets a message, so nothing on the way
    /// opens, closes or lights up.
    pub(super) fn draw(&self, point: (i32, i32)) {
        self.0.lock().unwrap().draw(point);
    }

    /// Whether moving the mouse now would disturb what we do.
    pub(super) fn shares_mouse(&self) -> bool {
        let state = self.0.lock().unwrap();
        !state.presses.is_empty() || state.borrowed.is_some()
    }

    pub(super) fn click_count(&self, count: u8) {
        self.0.lock().unwrap().click = count;
    }

    pub(super) fn move_to(&self, point: (i32, i32)) -> Result<(), DesktopError> {
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        let mut state = self.0.lock().unwrap();
        state.at = Some(point);
        state.draw(point);
        // The window that got the first press has the mouse until the last release.
        match state.presses.first().map(|press| press.route) {
            Some(Route::Messages(window)) => {
                post(window as HWND, WM_MOUSEMOVE, point, &state.presses).map_err(backend)
            }
            Some(Route::System) => state.borrow(point),
            Some(_) => Ok(()),
            None => {
                // Hovering is a courtesy. The press checks its target itself.
                if let Some(target) = under(point)
                    && target.input == MouseInput::Messages
                {
                    let _ = post(target.hit, WM_MOUSEMOVE, point, &[]);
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
            let turn = pair(key_state(&state.presses) as i32, delta * WHEEL_DELTA as i32);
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
        let ready = target.input == MouseInput::Automation
            && target.root == unsafe { GetForegroundWindow() };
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
