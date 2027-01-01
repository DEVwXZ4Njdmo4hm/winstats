//! Skip the opt-in warning only when the executable and its path are protected.
//! The helper is elevated, so testing whether its own token can write is misleading.

use std::path::Path;
use windows::Win32::Foundation::{GENERIC_ALL, GENERIC_WRITE, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows::core::{HSTRING, Owned, Result, w};

// Service SID of NT SERVICE\TrustedInstaller, independent of the display language.
fn installer_sid() -> Result<Owned<HLOCAL>> {
    let mut sid = PSID::default();
    unsafe {
        ConvertStringSidToSidW(w!("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"), &mut sid)?;
        Ok(Owned::new(HLOCAL(sid.0)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Part { Ancestor, Directory, Executable }

impl Part {
    fn risks(self) -> u32 {
        let common = GENERIC_WRITE.0 | GENERIC_ALL.0 | DELETE.0 | WRITE_DAC.0 | WRITE_OWNER.0
            | FILE_WRITE_ATTRIBUTES.0 | FILE_WRITE_EA.0;
        common | match self {
            Part::Executable => FILE_WRITE_DATA.0 | FILE_APPEND_DATA.0,
            Part::Directory => FILE_DELETE_CHILD.0 | FILE_ADD_FILE.0 | FILE_ADD_SUBDIRECTORY.0,
            // Permission to create a sibling (e.g. a folder at C:\) does not
            // grant permission to replace a protected directory on this path.
            Part::Ancestor => FILE_DELETE_CHILD.0,
        }
    }
}

// SAFETY: owner and dacl must come from a live Windows security descriptor.
unsafe fn restricted(owner: PSID, dacl: *const ACL, installer: PSID, part: Part) -> bool {
    let trusted = |sid: PSID| unsafe {
        !sid.is_invalid() && IsValidSid(sid).as_bool() && (
            IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
            || EqualSid(sid, installer).is_ok()
        )
    };
    // The owner can change the DACL. A null DACL allows unrestricted access.
    unsafe {
        if !trusted(owner) || dacl.is_null() || !IsValidAcl(dacl).as_bool() {
            return false;
        }
        for index in 0..u32::from((*dacl).AceCount) {
            let mut raw = std::ptr::null_mut();
            if GetAce(dacl, index, &mut raw).is_err() || raw.is_null() {
                return false;
            }
            let header = &*raw.cast::<ACE_HEADER>();
            if header.AceFlags & INHERIT_ONLY_ACE.0 as u8 != 0 || u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            // Do not infer safety from a deny entry or an unfamiliar ACE.
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
                return false;
            }
            let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
            if (*ace).Mask & part.risks() != 0 && !trusted(PSID((&raw mut (*ace).SidStart).cast())) {
                return false;
            }
        }
    }
    true
}

fn check(path: &Path, part: Part, installer: PSID) -> Result<bool> {
    unsafe {
        // Read attributes and permissions from the same object. Stop at links
        // and junctions rather than following them with the helper's privileges.
        let file = Owned::new(CreateFileW(
            &HSTRING::from(path.as_os_str()), READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None,
        )?);
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(*file, &mut info)?;
        let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || directory != (part != Part::Executable) {
            return Ok(false);
        }
        let mut owner = PSID::default();
        let mut dacl = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        GetSecurityInfo(*file, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner), None, Some(&mut dacl), None, Some(&mut sd)).ok()?;
        let _memory = Owned::new(HLOCAL(sd.0));
        Ok(restricted(owner, dacl, installer, part))
    }
}

pub(super) fn protected(exe: &Path) -> bool {
    if !super::local_path(exe) || exe.file_name().is_none() {
        return false;
    }
    let Ok(installer) = installer_sid() else { return false };
    let parts: Vec<_> = exe.ancestors().collect();
    parts.iter().enumerate().rev().all(|(i, path)| {
        let part = match i { 0 => Part::Executable, 1 => Part::Directory, _ => Part::Ancestor };
        check(path, part, PSID(installer.0)).unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};

    fn allows_skip(sddl: &str, part: Part) -> bool {
        let installer = installer_sid().unwrap();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut owner = PSID::default();
        let mut dacl = std::ptr::null_mut();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut sd, None).unwrap();
            let _memory = Owned::new(HLOCAL(sd.0));
            GetSecurityDescriptorOwner(sd, &mut owner, &mut Default::default()).unwrap();
            GetSecurityDescriptorDacl(sd, &mut Default::default(), &mut dacl, &mut Default::default()).unwrap();
            restricted(owner, dacl, PSID(installer.0), part)
        }
    }

    #[test]
    fn warning_depends_on_owner_and_effective_entries() {
        use Part::*;
        for part in [Executable, Directory, Ancestor] {
            assert!(allows_skip("O:SYD:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;BU)", part));
            assert!(allows_skip("O:BAD:(A;OICIIO;FA;;;AU)(A;;FR;;;BU)", part));
            assert!(!allows_skip("O:BUD:(A;;FR;;;BU)", part));
            assert!(!allows_skip("O:SYD:NO_ACCESS_CONTROL", part));
            for mask in ["GW", "GA", "SD", "WD", "WO"] {
                assert!(!allows_skip(&format!("O:BAD:(A;;{mask};;;AU)"), part));
            }
        }
        assert!(allows_skip("O:SYD:(A;;0x4;;;AU)", Ancestor));
        assert!(!allows_skip("O:SYD:(A;;0x40;;;AU)", Ancestor));
        assert!(!allows_skip("O:SYD:(A;;0x40;;;AU)", Directory));
        for part in [Executable, Directory] {
            assert!(!allows_skip("O:SYD:(A;;0x2;;;BU)", part));
            assert!(!allows_skip("O:SYD:(A;;0x4;;;WD)", part));
        }
        assert!(!protected(Path::new("winstats.exe")));
    }

    #[test]
    #[ignore = "read-only check of installed and user-writable Windows paths"]
    fn installed_startup_protection() {
        let installed = std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join(r"winstats\winstats.exe");
        let portable = std::env::current_exe().unwrap();
        for (path, expected) in [(installed, true), (portable, false)] {
            let result = protected(&path);
            println!("{}: skip warning = {result}", path.display());
            assert_eq!(result, expected);
        }
    }
}
