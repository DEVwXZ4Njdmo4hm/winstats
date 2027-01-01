//! One local, interactive logon task per Windows user. No credentials are stored.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_INVALIDARG, ERROR_FILE_NOT_FOUND, HLOCAL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Security::{LookupAccountNameW, PSID, SECURITY_MAX_SID_SIZE, SID_NAME_USE};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface, Owned, PCWSTR, PWSTR, Result};

fn scheduler<T>(f: impl FnOnce(&ITaskService) -> Result<T>) -> Result<T> {
    let _com = super::com()?;
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty)?;
        f(&service)
    }
}

fn source(sid: &str) -> BSTR {
    format!("winstats:logon:elevated:v1:{sid}").into()
}

fn executable() -> Result<BSTR> {
    let exe = std::env::current_exe()?;
    let path: Vec<u16> = exe.as_os_str().encode_wide().collect();
    // The scheduler expands environment variables in action paths. Only accept
    // a literal, absolute executable on a local fixed drive.
    if path.len() < 4 || path[1..3] != [b':' as u16, b'\\' as u16] || path.contains(&(b'%' as u16)) {
        return Err(E_INVALIDARG.into());
    }
    let root = [path[0], path[1], path[2], 0];
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
        return Err(E_INVALIDARG.into());
    }
    Ok(BSTR::from_wide(&path))
}

fn definition(service: &ITaskService, sid: &str, path: &BSTR) -> Result<ITaskDefinition> {
    unsafe {
        let task = service.NewTask(0)?;
        let registration = task.RegistrationInfo()?;
        registration.SetSource(&source(sid))?;
        registration.SetDescription(&BSTR::from("Start winstats as administrator when this user signs in."))?;
        let user = BSTR::from(sid);
        let principal = task.Principal()?;
        principal.SetUserId(&user)?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;
        let trigger: ILogonTrigger = task.Triggers()?.Create(TASK_TRIGGER_LOGON)?.cast()?;
        trigger.SetUserId(&user)?;
        let action: IExecAction = task.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
        action.SetPath(path)?;
        let settings = task.Settings()?;
        settings.SetAllowDemandStart(VARIANT_FALSE)?;
        settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)?;
        settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;
        Ok(task)
    }
}

// The scheduler can return a DOMAIN\user name even though we registered a SID.
fn is_user(account: &BSTR, sid: &str) -> Result<bool> {
    if account == sid {
        return Ok(true);
    }
    if account.is_empty() || account.contains(&0) || account.starts_with(&[b'S' as u16, b'-' as u16]) {
        return Ok(false);
    }
    let mut bytes = [0u32; (SECURITY_MAX_SID_SIZE / 4) as usize];
    let mut size = size_of_val(&bytes) as u32;
    let resolved = PSID(bytes.as_mut_ptr().cast());
    let mut domain = [0u16; 256];
    let mut domain_len = domain.len() as u32;
    let mut usage = SID_NAME_USE::default();
    let mut text = PWSTR::null();
    unsafe {
        LookupAccountNameW(PCWSTR::null(), PCWSTR(account.as_ptr()), Some(resolved), &mut size,
            Some(PWSTR(domain.as_mut_ptr())), &mut domain_len, &mut usage)?;
        ConvertSidToStringSidW(resolved, &mut text)?;
        let _allocation = Owned::new(HLOCAL(text.0.cast()));
        Ok(text.as_wide().iter().copied().eq(sid.encode_utf16()))
    }
}

// A portable copy may display the installed copy's state. Changing or
// removing a task always requires an exact executable match.
fn matches_path(path: &BSTR, exe: &BSTR, read_only: bool) -> bool {
    if path == exe { return true; }
    if path.contains(&0) || path.contains(&(b'%' as u16)) { return false; }
    let path = OsString::from_wide(path);
    path.eq_ignore_ascii_case(OsString::from_wide(exe))
        || (read_only && super::target(Path::new(&path)).is_some())
}

fn check_task(task: &ITaskDefinition, sid: &str, exe: &BSTR, read_only: bool) -> Result<bool> {
    unsafe {
        let mut marker = BSTR::new();
        task.RegistrationInfo()?.Source(&mut marker)?;
        let actions = task.Actions()?;
        let triggers = task.Triggers()?;
        let (mut na, mut nt) = (0, 0);
        actions.Count(&mut na)?;
        triggers.Count(&mut nt)?;
        if marker != source(sid) || na != 1 || nt != 1 {
            return Err(E_ACCESSDENIED.into());
        }
        let principal = task.Principal()?;
        let mut level = TASK_RUNLEVEL_TYPE::default();
        let mut logon = TASK_LOGON_TYPE::default();
        principal.RunLevel(&mut level)?;
        principal.LogonType(&mut logon)?;
        let trigger = triggers.get_Item(1)?;
        let logon_trigger: ILogonTrigger = trigger.cast()?;
        let action: IExecAction = actions.get_Item(1)?.cast()?;
        let (mut path, mut args) = (BSTR::new(), BSTR::new());
        action.Path(&mut path)?;
        action.Arguments(&mut args)?;
        let (mut user, mut on_logon) = (BSTR::new(), BSTR::new());
        principal.UserId(&mut user)?;
        logon_trigger.UserId(&mut on_logon)?;
        if level != TASK_RUNLEVEL_HIGHEST || logon != TASK_LOGON_INTERACTIVE_TOKEN || !args.is_empty()
            || !is_user(&user, sid)? || (on_logon != user && !is_user(&on_logon, sid)?)
        {
            return Err(E_ACCESSDENIED.into());
        }
        if !matches_path(&path, exe, read_only) {
            if !read_only && matches_path(&path, exe, true) { return Err(super::other_copy()); }
            return Err(E_ACCESSDENIED.into());
        }
        let mut enabled = VARIANT_FALSE;
        trigger.Enabled(&mut enabled)?;
        Ok(enabled == VARIANT_TRUE)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation { Inspect, CheckCurrent, Set(bool) }

fn access(sid: &str, operation: Operation) -> Result<bool> {
    // The SID comes from the current token. Never interpolate arbitrary text
    // into the task name or its security descriptor.
    if !sid.starts_with("S-1-") || !sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return Err(E_INVALIDARG.into());
    }
    scheduler(|service| unsafe {
        let folder = service.GetFolder(&BSTR::from("\\"))?;
        let name = BSTR::from(format!("winstats.Logon.{sid}"));
        let registered = match folder.GetTask(&name) {
            Ok(task) => Some(task),
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => None,
            Err(e) => return Err(e),
        };
        if registered.is_none() && operation != Operation::Set(true) {
            return Ok(false);
        }
        let exe = executable()?;
        if let Some(task) = &registered {
            let trigger_enabled = check_task(&task.Definition()?, sid, &exe, operation == Operation::Inspect)?;
            match operation {
                Operation::Inspect | Operation::CheckCurrent => return Ok(trigger_enabled && task.Enabled()? == VARIANT_TRUE),
                Operation::Set(false) => { folder.DeleteTask(&name, 0)?; return Ok(false); }
                Operation::Set(true) if trigger_enabled && task.Enabled()? == VARIANT_TRUE => return Ok(true),
                Operation::Set(true) => {}
            }
        }
        let task = definition(service, sid, &exe)?;
        let flag = if registered.is_some() { TASK_UPDATE } else { TASK_CREATE };
        // Let the non-elevated menu read the task. Only SYSTEM and administrators
        // can change the action, even when the principal is a split-token user.
        let sddl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})");
        folder.RegisterTaskDefinition(
            &name, &task, flag.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0, &VARIANT::from(sid),
            &VARIANT::default(), TASK_LOGON_INTERACTIVE_TOKEN, &VARIANT::from(sddl.as_str()),
        )?;
        Ok(true)
    })
}

pub(super) fn query(sid: &str) -> Result<bool> {
    access(sid, Operation::Inspect)
}

pub(super) fn check_current(sid: &str) -> Result<bool> {
    access(sid, Operation::CheckCurrent)
}

pub(super) fn set(sid: &str, enable: bool) -> Result<()> {
    access(sid, Operation::Set(enable)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "connects to the local scheduler and builds a definition in memory without registering it"]
    fn elevated_logon_definition_in_memory() {
        scheduler(|service| unsafe {
            let sid = "S-1-5-21-1-2-3-1001";
            let exe = BSTR::from(r"C:\Program Files\winstats\winstats.exe");
            let task = definition(service, sid, &exe)?;
            assert!(check_task(&task, sid, &exe, false)?);
            assert!(check_task(&task, sid, &BSTR::from(r"c:\PROGRAM FILES\WinStats\WinStats.exe"), false)?);
            assert!(check_task(&task, "S-1-5-21-1-2-3-1002", &exe, true).is_err());
            let portable = BSTR::from(r"C:\Portable\winstats.exe");
            assert!(check_task(&task, sid, &portable, true)?);
            assert!(check_task(&task, sid, &portable, false).is_err());
            let trigger = task.Triggers()?.get_Item(1)?;
            trigger.SetEnabled(VARIANT_FALSE)?;
            assert!(!check_task(&task, sid, &exe, true)?);
            trigger.SetEnabled(VARIANT_TRUE)?;
            let logon: ILogonTrigger = trigger.cast()?;
            logon.SetUserId(&BSTR::from("S-1-5-21-1-2-3-1002"))?;
            assert!(check_task(&task, sid, &exe, true).is_err());
            logon.SetUserId(&BSTR::from(sid))?;
            let settings = task.Settings()?;
            let mut limit = BSTR::new();
            settings.ExecutionTimeLimit(&mut limit)?;
            assert_eq!(limit, "PT0S");
            let mut battery = VARIANT_TRUE;
            settings.DisallowStartIfOnBatteries(&mut battery)?;
            assert_eq!(battery, VARIANT_FALSE);
            settings.StopIfGoingOnBatteries(&mut battery)?;
            assert_eq!(battery, VARIANT_FALSE);
            let action: IExecAction = task.Actions()?.get_Item(1)?.cast()?;
            action.SetArguments(&BSTR::from("unexpected"))?;
            assert!(check_task(&task, sid, &exe, true).is_err());
            Ok(())
        }).unwrap();
    }
}
