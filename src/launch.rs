//! Regular UI actions must not pass winstats' elevated token to a file
//! association. The explicit startup configuration helper lives in startup.rs.

use crate::{metrics::processes, util};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_INVALIDARG, HANDLE, HWND};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoAllowSetForegroundWindow, CoCreateInstance, IDispatch, IServiceProvider};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteW, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, MB_ICONWARNING, MB_OK, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{BSTR, HSTRING, Interface, Owned, PCWSTR, Result, w};

fn elevated(process: HANDLE) -> Result<bool> {
    let mut token = HANDLE::default();
    let mut info = TOKEN_ELEVATION::default();
    let mut len = 0;
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        GetTokenInformation(*token, TokenElevation, Some((&raw mut info).cast()), size_of_val(&info) as u32, &mut len)?;
    }
    Ok(info.TokenIsElevated != 0)
}

fn window_pid(window: HWND) -> Result<u32> {
    let mut pid = 0;
    if window.is_invalid() || unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) } == 0 || pid == 0 {
        return Err(E_ACCESSDENIED.into());
    }
    Ok(pid)
}

/// Obtain Explorer's desktop automation object, not an in-process Shell.Application.
/// Check the host even when UAC is disabled or a different account elevated winstats.
fn desktop_shell() -> Result<IShellDispatch2> {
    unsafe {
        let pid = window_pid(GetShellWindow())?;
        let host = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        let user = processes::current_sid().ok_or(E_ACCESSDENIED)?;
        if elevated(*host)? || processes::token_sid(*host).as_ref() != Some(&user) {
            return Err(E_ACCESSDENIED.into());
        }
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut hwnd = 0;
        let desktop = windows.FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        if window_pid(HWND(hwnd as isize as _))? != pid {
            return Err(E_ACCESSDENIED.into());
        }
        let services: IServiceProvider = desktop.cast()?;
        let browser: IShellBrowser = services.QueryService(&SID_STopLevelBrowser)?;
        let view: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
        view.cast::<IShellFolderViewDual>()?.Application()?.cast()
    }
}

fn dispatch(target: &OsStr, elevated: Result<bool>) -> Result<()> {
    if target.is_empty() || target.as_encoded_bytes().contains(&0) {
        return Err(E_INVALIDARG.into());
    }
    let _com = util::com()?;
    if elevated? {
        // Keep the user's default editor, including packaged apps and DDE.
        // Never retry in this process if the ordinary desktop is unavailable.
        let shell = desktop_shell()?;
        let file = BSTR::from_wide(&target.encode_wide().collect::<Vec<_>>());
        let empty = VARIANT::default();
        unsafe {
            let _ = CoAllowSetForegroundWindow(&shell, None);
            shell.ShellExecute(&file, &empty, &empty, &VARIANT::from("open"), &VARIANT::from(SW_SHOWNORMAL.0))
        }
    } else {
        // The normal ShellExecute path displays its own association errors.
        unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
        Ok(())
    }
}

pub fn open(target: &OsStr) {
    if let Err(error) = dispatch(target, elevated(unsafe { GetCurrentProcess() })) {
        crate::log!("standard user launch failed: {:?}", error.code());
        let message = HSTRING::from(crate::i18n::t("menu.open_error"));
        unsafe { MessageBoxW(None, &message, w!("winstats"), MB_OK | MB_ICONWARNING); }
    }
}

pub fn settings(uri: &str) {
    if matches!(uri, "ms-settings:batterysaver" | "ms-settings:powersleep") {
        open(OsStr::new(uri));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject};

    const READY: PCWSTR = w!("Local\\winstats.test.standard-desktop-launch");

    #[test]
    fn unknown_privileges_and_malformed_targets_never_launch() {
        assert_eq!(dispatch(OsStr::new("config.toml"), Err(E_ACCESSDENIED.into())).unwrap_err().code(), E_ACCESSDENIED);
        for elevated in [true, false] {
            for path in ["", "config.toml\0.exe"] {
                assert_eq!(dispatch(OsStr::new(path), Ok(elevated)).unwrap_err().code(), E_INVALIDARG);
            }
        }
    }

    #[test]
    #[ignore = "launches a hidden copy of the test binary through the signed-in desktop"]
    fn installed_desktop_broker() -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let _com = util::com()?;
        println!("Test process elevated: {}", elevated(unsafe { GetCurrentProcess() })?);
        let shell = desktop_shell()?;
        let exe = BSTR::from_wide(&std::env::current_exe()?.as_os_str().encode_wide().collect::<Vec<_>>());
        let args = VARIANT::from("--ignored --exact launch::tests::desktop_child_check");
        unsafe {
            assert!(OpenEventW(EVENT_MODIFY_STATE, false, READY).is_err());
            shell.ShellExecute(&exe, &args, &VARIANT::default(), &VARIANT::from("open"), &VARIANT::from(SW_HIDE.0))?;
        }
        for _ in 0..100 {
            if let Ok(event) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, READY) } {
                let event = unsafe { Owned::new(event) };
                return unsafe { SetEvent(*event) };
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("no confirmation from an unelevated child");
    }

    #[test]
    #[ignore = "child of installed_desktop_broker"]
    fn desktop_child_check() -> Result<()> {
        if !std::env::args().any(|arg| arg == "launch::tests::desktop_child_check") { return Ok(()); }
        unsafe {
            assert!(!elevated(GetCurrentProcess())?);
            // Create the event in the lower-integrity process so that only
            // the parent needs to signal across the integrity boundary.
            let event = Owned::new(CreateEventW(None, false, false, READY)?);
            assert_eq!(WaitForSingleObject(*event, 6000), windows::Win32::Foundation::WAIT_OBJECT_0);
        }
        Ok(())
    }
}
