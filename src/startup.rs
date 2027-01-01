//! Discover Windows logon entries when the menu opens. Only an explicit menu
//! command may change them. The program itself keeps its asInvoker manifest.

mod protection;
mod shortcuts;
mod task;

use crate::util::{pcwstr, wide};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::LazyLock;
use windows::Win32::Foundation::*;
use windows::Win32::Security::{Authorization::ConvertSidToStringSidW, PSID};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteExW, SHELLEXECUTEINFOW, SEE_MASK_FLAG_NO_UI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{w, Error, HSTRING, Owned, PCWSTR, PWSTR, Result};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("winstats");
const HELPER: &str = "--configure-winstats-logon";

fn com() -> Result<impl Drop> {
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 { unsafe { CoUninitialize() }; }
        }
    }
    let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if result == RPC_E_CHANGED_MODE {
        return Ok(Apartment(false));
    }
    result.ok()?;
    Ok(Apartment(true))
}

fn current_user() -> Result<String> {
    let mut sid = crate::metrics::processes::current_sid().ok_or_else(|| Error::from(E_ACCESSDENIED))?;
    let mut text = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(PSID(sid.as_mut_ptr().cast()), &mut text)?;
        let _memory = Owned::new(HLOCAL(text.0.cast()));
        Ok(String::from_utf16_lossy(text.as_wide()))
    }
}

fn local_path(path: &Path) -> bool {
    let Some(std::path::Component::Prefix(prefix)) = path.components().next() else { return false };
    let std::path::Prefix::Disk(letter) = prefix.kind() else { return false };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    path.is_absolute() && matches!(unsafe { GetDriveTypeW(pcwstr(&drive)) }, 2 | 3 | 6)
}

fn expand(path: &Path) -> Option<Cow<'_, Path>> {
    if !path.as_os_str().as_encoded_bytes().contains(&b'%') {
        return Some(Cow::Borrowed(path));
    }
    let raw = HSTRING::from(path.as_os_str());
    let size = unsafe { ExpandEnvironmentStringsW(&raw, None) };
    if !(2..=32768).contains(&size) { return None; }
    let mut data = vec![0; size as usize];
    if unsafe { ExpandEnvironmentStringsW(&raw, Some(&mut data)) } != size { return None; }
    Some(Cow::Owned(OsString::from_wide(&data[..data.len() - 1]).into()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target { Current, OtherCopy }

/// A different winstats installation counts for display only. Reject other
/// programs before any drive checks, and never resolve paths through the shell.
fn target(path: &Path) -> Option<Target> {
    static EXE: LazyLock<Option<std::path::PathBuf>> = LazyLock::new(|| std::env::current_exe().ok());
    let path = expand(path)?;
    let exe = EXE.as_deref()?;
    let target = if path.as_os_str().eq_ignore_ascii_case(exe.as_os_str()) {
        Target::Current
    } else if path.file_name()?.eq_ignore_ascii_case("winstats.exe") {
        Target::OtherCopy
    } else {
        return None;
    };
    local_path(&path).then_some(target)
}

fn same_path(path: &Path) -> bool {
    target(path) == Some(Target::Current)
}

fn other_copy() -> Error {
    Error::new(E_ACCESSDENIED, crate::i18n::t("menu.startup_other_copy"))
}

// Explorer keeps disabled startup entries in place. Read known disabled states
// only, never change the user's Startup Apps settings.
fn disabled_in_startup_apps(name: &OsStr, source: &str, machine: bool) -> bool {
    let root = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let key = wide(&format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\{source}"));
    let name = HSTRING::from(name);
    let mut bytes = [0u8; 32];
    let mut size = bytes.len() as u32;
    let rc = unsafe {
        RegGetValueW(root, pcwstr(&key), &name, RRF_RT_REG_BINARY, None, Some(bytes.as_mut_ptr().cast()), Some(&mut size))
    };
    rc == ERROR_SUCCESS && size >= 4 && matches!(bytes[0], 3 | 7)
}

fn run_entry() -> Result<Option<OsString>> {
    // Run commands have a 260-character limit. Leave room for a trailing NUL.
    let mut buf = [0u16; MAX_PATH as usize + 1];
    let mut bytes = size_of_val(&buf) as u32;
    let rc = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None,
            Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if matches!(rc, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) { return Ok(None); }
    rc.ok()?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(Some(OsString::from_wide(&buf[..end])))
}

fn direct_launch(command: &OsStr) -> Option<&Path> {
    let raw = command.to_str()?.trim();
    let path = if let Some(quoted) = raw.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else {
        // An executable passed as an argument is not itself a startup entry.
        if raw.as_bytes().windows(5).any(|s| s[..4].eq_ignore_ascii_case(b".exe") && s[4].is_ascii_whitespace()) {
            return None;
        }
        raw
    };
    let exe = Path::new(path);
    (!path.contains('"') && exe.extension()?.eq_ignore_ascii_case("exe")).then_some(exe)
}

fn write_run(command: Option<&OsStr>) -> Result<()> {
    unsafe {
        if let Some(command) = command {
            let value: Vec<_> = command.encode_wide().chain([0]).collect();
            if value.len() > MAX_PATH as usize + 1 {
                return Err(ERROR_FILENAME_EXCED_RANGE.into());
            }
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0,
                Some(value.as_ptr().cast()), (value.len() * 2) as u32).ok()
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).ok()
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub normal: bool,
    pub admin: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Change { EnableNormal, DisableNormal, EnableAdmin, DisableAdmin }

impl State {
    pub fn normal_enabled() -> bool {
        let normal = run_entry().ok().flatten().as_deref().and_then(direct_launch).and_then(target).is_some()
            && !disabled_in_startup_apps(OsStr::new("winstats"), "Run", false);
        normal || shortcuts::enabled()
    }

    pub fn read() -> Self {
        // Keep one COM apartment across shortcut and scheduler queries. The
        // two callers also support being used individually by a menu command.
        let _com = com().ok();
        Self {
            normal: Self::normal_enabled(),
            admin: current_user().and_then(|sid| task::query(&sid)).unwrap_or(false),
        }
    }

    fn toggle(self, admin: bool) -> Change {
        match (admin, self.normal, self.admin) {
            (true, _, false) => Change::EnableAdmin,
            (true, _, true) => Change::DisableAdmin,
            (false, false, _) => Change::EnableNormal,
            (false, true, _) => Change::DisableNormal,
        }
    }
}

/// Stage shortcut moves, then update the user's Run entry. Roll both back if
/// the scheduler rejects the final change.
fn change_normal(normal: bool, finish: impl FnOnce() -> Result<()>) -> Result<()> {
    let old = run_entry()?;
    let disabled = disabled_in_startup_apps(OsStr::new("winstats"), "Run", false);
    if !disabled && let Some(value) = &old {
        match direct_launch(value).and_then(target) {
            Some(Target::Current) => {}
            Some(Target::OtherCopy) => return Err(other_copy()),
            None => return Err(E_ACCESSDENIED.into()),
        }
    }
    let links = shortcuts::set_enabled(normal)?;
    let run = normal && !links.restored();
    if run && disabled {
        return Err(E_ACCESSDENIED.into());
    }
    // Leave entries disabled in Windows Startup Apps untouched.
    let changed = !disabled && run != old.is_some();
    if changed {
        if run {
            let mut quoted = OsString::from("\"");
            quoted.push(std::env::current_exe()?);
            quoted.push("\"");
            write_run(Some(&quoted))?;
        } else {
            write_run(None)?;
        }
    }
    if let Err(error) = finish() {
        if changed { write_run(old.as_deref())?; }
        return Err(error);
    }
    links.commit();
    Ok(())
}

fn warning(path: &Path) -> String {
    crate::i18n::tf("menu.startup_warning", &[("path", &path.to_string_lossy())])
}

fn confirm_admin() -> Result<bool> {
    let path = std::env::current_exe()?;
    if protection::protected(&path) {
        return Ok(true);
    }
    let text = warning(&path);
    let style = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND;
    Ok(unsafe { MessageBoxW(None, pcwstr(&wide(&text)), w!("winstats"), style) } == IDYES)
}

fn elevated_change(change: Change, sid: &str) -> Result<()> {
    match change {
        // Disabling a task must never move a shortcut or delete a Run entry.
        Change::DisableAdmin => task::set(sid, false),
        Change::EnableAdmin if !confirm_admin()? => Ok(()),
        Change::EnableAdmin => change_normal(false, || task::set(sid, true)),
        Change::EnableNormal => change_normal(true, || task::set(sid, false)),
        Change::DisableNormal => Err(E_INVALIDARG.into()),
    }
}

fn request(change: Change) -> Result<()> {
    if change == Change::DisableNormal {
        return change_normal(false, || Ok(()));
    }
    let sid = current_user()?;
    // Check ownership before requesting elevation or moving any shortcuts.
    let active = task::check_current(&sid)?;
    if change == Change::EnableNormal && !active {
        return change_normal(true, || Ok(()));
    }
    if change == Change::DisableAdmin && !active { return Ok(()); }
    if unsafe { IsUserAnAdmin() }.as_bool() {
        return elevated_change(change, &sid);
    }
    // Let Windows ask for consent. No startup files have been moved yet.
    let action = match change {
        Change::EnableNormal => "normal",
        Change::EnableAdmin => "admin",
        Change::DisableAdmin => "off",
        Change::DisableNormal => return Err(E_INVALIDARG.into()),
    };
    let lang = crate::i18n::current_language();
    let params = wide(&format!("{HELPER} {action} {sid} {lang}"));
    let path = HSTRING::from(std::env::current_exe()?.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: pcwstr(&params),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut info) } {
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        result => result,
    }
}

fn report(result: Result<()>) {
    if let Err(e) = result {
        let text = wide(&format!("{}\n\n{e}", crate::i18n::t("menu.startup_error")));
        unsafe { MessageBoxW(None, pcwstr(&text), w!("winstats"), MB_OK | MB_ICONWARNING); }
    }
}

pub fn toggle(state: State, admin: bool) {
    report(request(state.toggle(admin)));
}

// The privileged invocation accepts neither executable paths nor commands.
// Reject credentials for a different Windows account before changing anything.
fn helper(args: &[String]) -> Result<()> {
    let [action, expected, lang] = args else { return Err(E_INVALIDARG.into()) };
    if !matches!(lang.as_str(), "en" | "zh") { return Err(E_INVALIDARG.into()); }
    crate::i18n::set_language(lang);
    let change = match action.as_str() {
        "normal" => Change::EnableNormal,
        "admin" => Change::EnableAdmin,
        "off" => Change::DisableAdmin,
        _ => return Err(E_INVALIDARG.into()),
    };
    let sid = current_user()?;
    if !unsafe { IsUserAnAdmin() }.as_bool() || sid != *expected {
        return Err(E_ACCESSDENIED.into());
    }
    // Revalidate after the UAC prompt. A helper may only change a logon task,
    // never configure ordinary startup on its own.
    let active = task::check_current(&sid)?;
    if !active && change != Change::EnableAdmin {
        return Err(E_ACCESSDENIED.into());
    }
    elevated_change(change, &sid)
}

pub fn handle_helper(args: &[String]) -> bool {
    if args.get(1).is_none_or(|s| s != HELPER) { return false; }
    report(helper(&args[2..]));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_one_startup_mode_replaces_the_other() {
        let off = State::default();
        let normal = State { normal: true, admin: false };
        let admin = State { normal: false, admin: true };
        assert_eq!(off.toggle(false), Change::EnableNormal);
        assert_eq!(off.toggle(true), Change::EnableAdmin);
        assert_eq!(admin.toggle(true), Change::DisableAdmin);
        assert_eq!(normal.toggle(false), Change::DisableNormal);
        assert_eq!(normal.toggle(true), Change::EnableAdmin);
        assert_eq!(admin.toggle(false), Change::EnableNormal);
        let both = State { normal: true, admin: true };
        assert_eq!(both.toggle(false), Change::DisableNormal);
        assert_eq!(both.toggle(true), Change::DisableAdmin);
    }

    #[test]
    fn startup_recognizes_only_local_direct_launches() {
        let direct = |s: &str| direct_launch(OsStr::new(s)).and_then(target).is_some();
        assert!(direct(r#""C:\Program Files\winstats\winstats.exe""#));
        assert!(direct(r"%LOCALAPPDATA%\Programs\winstats\winstats.exe"));
        assert!(!direct(r#""C:\winstats.exe" --diag"#));
        assert!(!direct(r"C:\other.exe C:\software\winstats.exe"));
        assert!(!direct(r"C:\other.exe"));
        assert!(!direct(r"\\server\share\winstats.exe"));
        assert!(!direct("winstats.exe"));
        assert!(helper(&["admin".into(), "S-1-0-0".into()]).is_err());
        assert!(helper(&["admin".into(), "S-1-0-0".into(), "en".into()]).is_err());
        assert!(helper(&["admin".into(), "S-1-0-0".into(), "extra".into()]).is_err());
    }

    #[test]
    fn elevation_warning_identifies_the_actual_executable_in_both_languages() {
        let path = Path::new(r"C:\Apps & Tools\工具\winstats.exe");
        for (language, notice) in [("en", "replaces the file"), ("zh", "替换了这个文件")] {
            crate::i18n::set_language(language);
            assert_eq!(crate::i18n::current_language(), language);
            let message = warning(path);
            assert!(message.contains(notice));
            assert!(message.contains(path.to_str().unwrap()));
            assert!(!message.contains("{path}"));
        }
    }

    #[test]
    #[ignore = "read-only check of the actual Windows startup sources"]
    fn installed_startup_state() -> Result<()> {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let handles = || -> Result<u32> {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n)?; }
            Ok(n)
        };
        let sid = current_user()?;
        let task = task::query(&sid);
        let shortcut = shortcuts::enabled();
        let state = State::read();
        assert!(!shortcut || state.normal);
        let mut elapsed = Vec::new();
        let mut counts = Vec::new();
        for i in 0..105 {
            let start = std::time::Instant::now();
            let _ = State::read();
            if i >= 4 { elapsed.push(start.elapsed()); }
            if i % 25 == 4 { counts.push(handles()?); }
        }
        elapsed.sort_unstable();
        println!("Detected {state:?}, Startup shortcut={shortcut}, median {:?}, handles {counts:?}", elapsed[50]);
        assert_eq!(state.admin, task?);
        Ok(())
    }
}
