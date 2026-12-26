//! Prompts that only the user can answer, and windows that refuse our input.
//!
//! An administrator prompt normally opens on a separate secure desktop. Until
//! it closes, screen capture and `SendInput` fail and the input hooks are silent.

use std::{io, sync::OnceLock};

use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, INVALID_HANDLE_VALUE, POINT},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_READOBJECTS, GetThreadDesktop, GetUserObjectInformationW,
                OpenInputDesktop, UOI_NAME,
            },
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetForegroundWindow, PostMessageW, RegisterWindowMessageW,
            WindowFromPoint,
        },
    },
    core::w,
};

use super::{PhysicalPixels, focus, win32_plan};

/// Whether Windows waits for the user on a prompt or on the lock screen.
pub(super) fn system_prompt() -> bool {
    other_desktop() || foreground_prompt()
}

fn desktop_name(desktop: HANDLE) -> Option<String> {
    let mut name = [0u16; 128];
    let mut bytes = 0;
    let ok = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut bytes,
        )
    };
    let len = name.iter().position(|&unit| unit == 0)?;
    (ok != 0 && len > 0).then(|| String::from_utf16_lossy(&name[..len]))
}

/// Whether the keyboard and mouse belong to another desktop than ours.
fn other_desktop() -> bool {
    unsafe {
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if input.is_null() {
            // Only the system may open the secure desktop.
            return io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
        }
        let current = desktop_name(input);
        CloseDesktop(input);
        let own = desktop_name(GetThreadDesktop(GetCurrentThreadId()));
        matches!((current, own), (Some(current), Some(own)) if !current.eq_ignore_ascii_case(&own))
    }
}

/// Some prompts stay on the normal desktop, for example a network sign-in, or
/// every administrator prompt when the secure desktop is turned off.
fn foreground_prompt() -> bool {
    let window = unsafe { GetForegroundWindow() };
    let Some(pid) = focus::process_id(window) else {
        return false;
    };
    // The prompt can run as the system, which hides its path from us.
    focus::process_name(pid)
        .or_else(|| listed_name(pid))
        .is_some_and(|name| win32_plan::prompt_process(&name))
}

/// The file name from the process list, which needs no access to the process.
fn listed_name(pid: u32) -> Option<String> {
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut name = None;
        let mut more = Process32FirstW(list, &mut entry) != 0;
        while more {
            if entry.th32ProcessID == pid {
                let len = entry.szExeFile.iter().position(|&unit| unit == 0);
                name = len.map(|len| String::from_utf16_lossy(&entry.szExeFile[..len]));
                break;
            }
            more = Process32NextW(list, &mut entry) != 0;
        }
        CloseHandle(list);
        name
    }
}

/// Whether Windows drops our input to the window at this point, or to the
/// foreground window for the keyboard. `SendInput` never reports that.
pub(super) fn refuses_input(point: Option<(i32, i32)>) -> bool {
    let window = match point {
        Some((x, y)) => {
            let Ok(_pixels) = PhysicalPixels::enter() else {
                return false;
            };
            unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
        }
        None => unsafe { GetForegroundWindow() },
    };
    !window.is_null() && refuses_messages(window)
}

/// The rule that drops input also refuses ordinary messages, and says so.
/// No program knows this message, so a window that accepts it ignores it.
fn refuses_messages(window: HWND) -> bool {
    static PROBE: OnceLock<u32> = OnceLock::new();
    let probe = *PROBE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("FlyDive.InputProbe")) });
    probe != 0
        && unsafe { PostMessageW(window, probe, 0, 0) } == 0
        && io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Security::{
            CreateWellKnownSid, DuplicateTokenEx, SID_AND_ATTRIBUTES, SecurityAnonymous,
            SetTokenInformation, TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL, TokenIntegrityLevel,
            TokenPrimary, WinLowLabelSid,
        },
        System::{
            StationsAndDesktops::{CreateDesktopW, SetThreadDesktop, SwitchDesktop},
            Threading::{
                CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
                PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        },
    };

    const WINDOW: &str = "FLYDIVE_TEST_PROBE_WINDOW";
    const REFUSED: u32 = 42;
    const ACCEPTED: u32 = 43;

    fn check(ok: i32, call: &str) {
        assert_ne!(ok, 0, "{call}: {}", io::Error::last_os_error());
    }

    #[test]
    fn processes_are_named_without_access_to_them() {
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(listed_name(std::process::id()), Some(own));
        assert_eq!(listed_name(u32::MAX), None);
    }

    #[test]
    #[ignore = "switches the whole screen to an empty desktop for a moment"]
    fn another_input_desktop_counts_as_a_prompt() {
        struct Back(HANDLE);
        impl Drop for Back {
            fn drop(&mut self) {
                unsafe { SwitchDesktop(self.0) };
            }
        }
        const GENERIC_ALL: u32 = 0x1000_0000;
        assert!(!system_prompt());
        unsafe {
            let own = GetThreadDesktop(GetCurrentThreadId());
            let other = CreateDesktopW(w!("FlyDiveTest"), null(), null(), 0, GENERIC_ALL, null());
            assert!(!other.is_null(), "{}", io::Error::last_os_error());
            {
                let _back = Back(own);
                check(SwitchDesktop(other), "SwitchDesktop");
                assert!(system_prompt());
                // On that desktop it is not another one.
                std::thread::spawn({
                    let other = other as usize;
                    move || {
                        check(SetThreadDesktop(other as HANDLE), "SetThreadDesktop");
                        assert!(!other_desktop());
                    }
                })
                .join()
                .unwrap();
            }
            CloseDesktop(other);
        }
        assert!(!system_prompt());
    }

    /// Runs as the child of the test below.
    #[test]
    #[ignore = "helper process"]
    fn probe_child() {
        if let Ok(window) = std::env::var(WINDOW) {
            let window = window.parse::<usize>().unwrap() as HWND;
            let refused = refuses_messages(window);
            std::process::exit(if refused { REFUSED } else { ACCEPTED } as i32);
        }
    }

    /// Start this test program with fewer rights, as FlyDive has beside an
    /// administrator's window.
    unsafe fn run_with_low_integrity(command: &str) -> u32 {
        const SE_GROUP_INTEGRITY: u32 = 0x20;
        unsafe {
            let (mut own, mut low) = (null_mut(), null_mut());
            check(
                OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own),
                "OpenProcessToken",
            );
            check(
                DuplicateTokenEx(
                    own,
                    TOKEN_ALL_ACCESS,
                    null(),
                    SecurityAnonymous,
                    TokenPrimary,
                    &mut low,
                ),
                "DuplicateTokenEx",
            );
            let mut sid = [0u32; 17];
            let mut len = size_of_val(&sid) as u32;
            check(
                CreateWellKnownSid(
                    WinLowLabelSid,
                    null_mut(),
                    sid.as_mut_ptr().cast(),
                    &mut len,
                ),
                "CreateWellKnownSid",
            );
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid.as_mut_ptr().cast(),
                    Attributes: SE_GROUP_INTEGRITY,
                },
            };
            check(
                SetTokenInformation(
                    low,
                    TokenIntegrityLevel,
                    (&raw const label).cast(),
                    size_of_val(&label) as u32 + len,
                ),
                "SetTokenInformation",
            );
            let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut child = PROCESS_INFORMATION::default();
            check(
                CreateProcessAsUserW(
                    low,
                    null(),
                    command.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    0,
                    null(),
                    null(),
                    &startup,
                    &mut child,
                ),
                "CreateProcessAsUserW",
            );
            let mut code = 0;
            assert_eq!(WaitForSingleObject(child.hProcess, 30_000), 0);
            check(
                GetExitCodeProcess(child.hProcess, &mut code),
                "GetExitCodeProcess",
            );
            for handle in [child.hThread, child.hProcess, low, own] {
                CloseHandle(handle);
            }
            code
        }
    }

    #[test]
    #[ignore = "starts a process with fewer rights"]
    fn a_window_with_more_rights_refuses_the_probe() {
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("FlyDive probe test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!window.is_null());
        assert!(!refuses_messages(window));
        let name = "desktop::win32::prompt::tests::probe_child";
        let exe = std::env::current_exe().unwrap();
        // SAFETY: these tests run one at a time, see the CI workflow.
        unsafe { std::env::set_var(WINDOW, (window as usize).to_string()) };
        let equal = std::process::Command::new(&exe)
            .args(["--exact", name, "--ignored"])
            .status()
            .unwrap();
        assert_eq!(equal.code(), Some(ACCEPTED as i32));
        let command = format!("\"{}\" --exact {name} --ignored", exe.display());
        assert_eq!(unsafe { run_with_low_integrity(&command) }, REFUSED);
        unsafe {
            std::env::remove_var(WINDOW);
            DestroyWindow(window);
        }
    }
}
