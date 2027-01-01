//! Read local Startup shortcuts without resolving or launching their targets.
//! Only explicit menu actions may move this user's shortcuts.

use super::{Target, com, disabled_in_startup_apps, local_path, same_path};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{E_ACCESSDENIED, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
    MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_RoamingAppData, FOLDERID_Startup, IShellLinkW, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    SLGP_RAWPATH, ShellLink,
};
use windows::core::{GUID, Interface, PCWSTR, Result};

pub(super) fn enabled() -> bool {
    let Ok(_com) = com() else { return false };
    [(FOLDERID_Startup, false), (FOLDERID_CommonStartup, true)].into_iter().any(|(folder, machine)| {
        known_folder(&folder).and_then(|path| has_shortcut(&path, machine)).unwrap_or(false)
    })
}

fn known_folder(folder: &GUID) -> Result<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder, KF_FLAG_DONT_VERIFY, None)?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(path)
    }
}

fn on_disk(meta: &fs::Metadata) -> bool {
    let skip = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    meta.file_attributes() & skip.0 == 0
}

fn directory_exists(path: &Path) -> Result<bool> {
    if !local_path(path) || path.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(E_ACCESSDENIED.into());
    }
    // A redirected parent can point off the drive. Check from the root down.
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && on_disk(&meta) => {}
            Ok(_) => return Err(E_ACCESSDENIED.into()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

fn shortcut_target(path: &Path) -> Result<Option<PathBuf>> {
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let file: IPersistFile = link.cast()?;
    unsafe { file.Load(PCWSTR(name.as_ptr()), STGM_READ)? };
    target(&link)
}

fn target(link: &IShellLinkW) -> Result<Option<PathBuf>> {
    // Only the presence of arguments matters. A diagnostic launch exits immediately.
    let mut args = [0; MAX_PATH as usize];
    unsafe { link.GetArguments(&mut args)? };
    if args[0] != 0 {
        return Ok(None);
    }
    // Do not request target metadata or call Resolve, which may search for moved files.
    let mut target = [0; MAX_PATH as usize];
    unsafe { link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)? };
    Ok(target.iter().position(|&c| c == 0).filter(|&n| n != 0).map(|n| PathBuf::from(OsString::from_wide(&target[..n]))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan { Detect, User, Backup }

fn links(dir: &Path, scan: Scan, disabled: impl Fn(&OsStr) -> bool) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !directory_exists(dir)? {
        return Ok(found);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        let meta = entry.metadata()?;
        if !meta.is_file() || !on_disk(&meta) {
            if scan == Scan::Backup { return Err(E_ACCESSDENIED.into()); }
            continue;
        }
        let Some(target) = shortcut_target(&path).ok().flatten().as_deref().and_then(super::target) else {
            if scan == Scan::Backup { return Err(E_ACCESSDENIED.into()); }
            continue;
        };
        // Only matching links need a Startup Apps registry query.
        if disabled(&entry.file_name()) {
            if scan == Scan::Backup { return Err(E_ACCESSDENIED.into()); }
            continue;
        }
        if scan != Scan::Detect && target != Target::Current {
            return Err(super::other_copy());
        }
        found.push(path);
        if scan == Scan::Detect { break; }
    }
    Ok(found)
}

fn has_shortcut(folder: &Path, machine: bool) -> Result<bool> {
    Ok(!links(folder, Scan::Detect, |name| disabled_in_startup_apps(name, "StartupFolder", machine))?.is_empty())
}

pub(super) struct Change {
    restored: bool,
    moved: Vec<(PathBuf, PathBuf)>,
}

impl Change {
    pub(super) fn restored(&self) -> bool {
        self.restored
    }

    pub(super) fn commit(mut self) {
        self.moved.clear();
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        if self.moved.is_empty() { return; }
        let Ok(_com) = com() else { return };
        for (from, to) in self.moved.iter().rev() {
            if move_link(to, from).is_err() {
                crate::log!("could not roll back a Startup shortcut move");
            }
        }
    }
}

// Recheck both directories and the exact target at the point of each move,
// including rollback. Never replace a file or copy across volume boundaries.
fn move_link(from: &Path, to: &Path) -> Result<()> {
    for path in [from, to] {
        if !directory_exists(path.parent().ok_or(E_ACCESSDENIED)?)? {
            return Err(E_ACCESSDENIED.into());
        }
    }
    let meta = fs::symlink_metadata(from)?;
    if !meta.is_file() || !on_disk(&meta) || !shortcut_target(from)?.is_some_and(|exe| same_path(&exe)) {
        return Err(E_ACCESSDENIED.into());
    }
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dst) = (wide(from), wide(to));
    unsafe { MoveFileExW(PCWSTR(src.as_ptr()), PCWSTR(dst.as_ptr()), MOVEFILE_WRITE_THROUGH) }
}

pub(super) fn set_enabled(enable: bool) -> Result<Change> {
    let _com = com()?;
    let config = crate::util::config_dir();
    let expected = known_folder(&FOLDERID_RoamingAppData)?.join("winstats");
    let startup = known_folder(&FOLDERID_Startup)?;
    let common = known_folder(&FOLDERID_CommonStartup)?;
    let backup = config.join("startup-backup");
    // Never write to the common Startup folder, even if a known folder was redirected.
    if !config.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
        || startup.as_os_str().eq_ignore_ascii_case(&common)
        || backup.as_os_str().eq_ignore_ascii_case(&common)
        || startup.as_os_str().eq_ignore_ascii_case(&backup)
        || has_shortcut(&common, true)?
    {
        return Err(E_ACCESSDENIED.into());
    }
    change(enable, &startup, &backup, |name| disabled_in_startup_apps(name, "StartupFolder", false))
}

fn change(enable: bool, startup: &Path, backup: &Path, disabled: impl Fn(&OsStr) -> bool) -> Result<Change> {
    let active = links(startup, Scan::User, &disabled)?;
    let mut change = Change { restored: enable && !active.is_empty(), moved: Vec::new() };
    let (sources, dest) = if enable {
        (links(backup, Scan::Backup, disabled)?, startup)
    } else {
        (active, backup)
    };
    if !sources.is_empty() && !directory_exists(dest)? {
        fs::create_dir(dest)?;
    }
    for from in sources {
        let to = dest.join(from.file_name().ok_or(E_ACCESSDENIED)?);
        move_link(&from, &to)?;
        change.moved.push((from, to));
        change.restored = enable;
    }
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_link() -> Result<IShellLinkW> {
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
        let exe = std::env::current_exe().unwrap();
        let name: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
        unsafe { link.SetPath(PCWSTR(name.as_ptr()))? };
        Ok(link)
    }

    #[test]
    fn only_a_direct_launch_matches_an_in_memory_shortcut() -> Result<()> {
        let _com = com()?;
        let link = test_link()?;
        assert!(target(&link)?.is_some_and(|p| same_path(&p)));
        unsafe { link.SetArguments(windows::core::w!("--diag report.txt"))? };
        assert!(target(&link)?.is_none());
        Ok(())
    }

    #[test]
    fn private_shortcut_round_trip_rolls_back_and_never_overwrites() -> Result<()> {
        let _com = com()?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let temp = std::env::temp_dir();
        assert!(directory_exists(&temp)?);
        let root = temp.join(format!("winstats-link-{}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let startup = root.join("Test Startup");
        let backup = root.join("startup-backup");
        fs::create_dir(&startup)?;
        let name = "Renamed shortcut.LNK";
        let active = startup.join(name);
        let saved = backup.join(name);
        let path: Vec<_> = active.as_os_str().encode_wide().chain([0]).collect();
        unsafe { test_link()?.cast::<IPersistFile>()?.Save(PCWSTR(path.as_ptr()), true)? };
        let bytes = fs::read(&active)?;
        change(false, &startup, &backup, |_| true)?.commit();
        assert!(active.exists());
        let toggle = |enable| change(enable, &startup, &backup, |_| false);
        let pending = toggle(false)?;
        assert!(saved.exists() && !active.exists());
        drop(pending);
        assert!(active.exists() && !saved.exists());
        toggle(false)?.commit();
        fs::write(&active, b"conflict")?;
        assert!(toggle(true).is_err());
        assert_eq!(fs::read(&active)?, b"conflict");
        fs::remove_file(&active)?;
        let restored = toggle(true)?;
        assert!(restored.restored());
        restored.commit();
        assert_eq!(fs::read(&active)?, bytes);
        assert!(toggle(true)?.restored());
        fs::remove_file(active)?;
        fs::write(&saved, b"invalid backup")?;
        assert!(toggle(true).is_err());
        fs::remove_file(saved)?;
        fs::remove_dir(startup)?;
        fs::remove_dir(backup)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
