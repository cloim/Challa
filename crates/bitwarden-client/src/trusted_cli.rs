//! Validate Windows executable paths against principals allowed to install software for this user.
use std::{
    ffi::{c_void, OsString},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf, Prefix},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL},
        Security::{Authorization::*, *},
        Storage::FileSystem::GetDriveTypeW,
        System::{
            SystemInformation::GetSystemDirectoryW,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
};

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the Windows APIs used here allocate these buffers for LocalFree.
            unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }
}

pub(crate) struct TrustedPaths {
    user: Vec<usize>,
    installers: [LocalAllocation; 3],
}

impl TrustedPaths {
    pub(crate) fn for_current_user() -> Option<Self> {
        let mut process_token = HANDLE::default();
        let mut length = 0;
        // SAFETY: the process pseudo handle is valid, and all output pointers refer to
        // initialized writable storage. The owned token handle is closed below.
        let user = unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut process_token).ok()?;
            let _ = GetTokenInformation(process_token, TokenUser, None, 0, &mut length);
            let mut user = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
            let queried = GetTokenInformation(
                process_token,
                TokenUser,
                Some(user.as_mut_ptr().cast()),
                length,
                &mut length,
            );
            let _ = CloseHandle(process_token);
            queried.ok()?;
            user
        };
        let sid = |name: PCWSTR| {
            let mut sid = PSID::default();
            // SAFETY: name is a constant NUL-terminated SID string and sid is writable.
            unsafe { ConvertStringSidToSidW(name, &mut sid) }.ok()?;
            Some(LocalAllocation(sid.0))
        };
        Some(Self {
            user,
            installers: [
                sid(w!("S-1-5-18"))?,     // SYSTEM
                sid(w!("S-1-5-32-544"))?, // Administrators
                sid(w!(
                    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
                ))?, // TrustedInstaller
            ],
        })
    }

    fn trusts(&self, sid: PSID) -> bool {
        if sid.0.is_null() || size_of_val(self.user.as_slice()) < size_of::<TOKEN_USER>() {
            return false;
        }
        // SAFETY: GetTokenInformation populated aligned, owned storage; the ACL or
        // ownership SID is valid for the lifetime of its security descriptor.
        unsafe {
            let user = (*self.user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            EqualSid(user, sid).is_ok()
                || self
                    .installers
                    .iter()
                    .any(|installer| EqualSid(PSID(installer.0), sid).is_ok())
        }
    }

    pub(crate) fn executable(&self, candidate: &Path) -> Option<PathBuf> {
        if !candidate.is_absolute() || !candidate.is_file() {
            return None;
        }
        let resolved = candidate.canonicalize().ok()?;
        if !resolved
            .file_name()?
            .eq_ignore_ascii_case(candidate.file_name()?)
        {
            return None;
        }
        // Keep the resolved local path for both validation and subsequent execution.
        let Some(Component::Prefix(prefix)) = resolved.components().next() else {
            return None;
        };
        let drive = match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return None,
        };
        let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
        // SAFETY: root is a NUL-terminated drive path.
        const DRIVE_FIXED: u32 = 3;
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
            return None;
        }
        let chain: Vec<_> = resolved
            .ancestors()
            .filter(|path| path.has_root())
            .collect();
        for part in chain.into_iter().rev() {
            let metadata = std::fs::symlink_metadata(part).ok()?;
            const REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & REPARSE_POINT != 0
                || !self.protected(part, metadata.is_dir(), part.parent().is_none())
            {
                return None;
            }
        }
        Some(resolved)
    }

    fn protected(&self, path: &Path, directory: bool, volume_root: bool) -> bool {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let mut owner = PSID::default();
        let mut acl = std::ptr::null_mut();
        let mut label = std::ptr::null_mut();
        // SAFETY: the path is NUL-terminated and output pointers refer to valid
        // storage. The SID and ACL remain borrowed from the descriptor until it is freed.
        unsafe {
            let result = GetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut acl),
                Some(&mut label),
                &mut descriptor,
            );
            let _allocation = LocalAllocation(descriptor.0);
            if result.is_err() || acl.is_null() || !self.trusts(owner) || !medium_or_higher(label) {
                return false;
            }
            let mut info = ACL_SIZE_INFORMATION::default();
            if GetAclInformation(
                acl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
            .is_err()
            {
                return false;
            }
            for index in 0..info.AceCount {
                let mut entry = std::ptr::null_mut();
                if GetAce(acl, index, &mut entry).is_err() || entry.is_null() {
                    return false;
                }
                let header = &*entry.cast::<ACE_HEADER>();
                if u32::from(header.AceFlags) & INHERIT_ONLY_ACE.0 != 0 {
                    continue;
                }
                match header.AceType {
                    1 | 6 | 10 | 12 => continue, // deny ACEs only restrict existing access
                    0 if usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>() => {
                        let entry = &*entry.cast::<ACCESS_ALLOWED_ACE>();
                        if can_replace(entry.Mask, directory, volume_root)
                            && !self.trusts(PSID((&entry.SidStart as *const u32).cast_mut().cast()))
                        {
                            return false;
                        }
                    }
                    _ => return false, // unfamiliar grants have no verified principal
                }
            }
        }
        true
    }
}

fn medium_or_higher(label: *const ACL) -> bool {
    // Windows treats objects without an explicit integrity label as medium.
    if label.is_null() {
        return true;
    }
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: label is a borrowed SACL from the still-live security descriptor.
    unsafe {
        if GetAclInformation(
            label,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
        .is_err()
        {
            return false;
        }
        for index in 0..info.AceCount {
            let mut entry = std::ptr::null_mut();
            if GetAce(label, index, &mut entry).is_err() || entry.is_null() {
                return false;
            }
            let header = &*entry.cast::<ACE_HEADER>();
            const MANDATORY_LABEL_ACE: u8 = 17;
            if header.AceType != MANDATORY_LABEL_ACE
                || u32::from(header.AceFlags) & INHERIT_ONLY_ACE.0 != 0
            {
                continue;
            }
            // A mandatory integrity SID has exactly one 32-bit subauthority.
            let mandatory_ace_size = size_of::<SYSTEM_MANDATORY_LABEL_ACE>() + 8;
            if usize::from(header.AceSize) < mandatory_ace_size {
                return false;
            }
            let entry = &*entry.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
            let sid = PSID((&entry.SidStart as *const u32).cast_mut().cast());
            if !IsValidSid(sid).as_bool()
                || *GetSidSubAuthorityCount(sid) != 1
                || *GetSidSubAuthority(sid, 0) < 0x2000
                || entry.Mask & 1 == 0
            // SYSTEM_MANDATORY_LABEL_NO_WRITE_UP
            {
                return false;
            }
        }
    }
    true
}

fn can_replace(mask: u32, directory: bool, volume_root: bool) -> bool {
    // DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_WRITE, GENERIC_ALL all change trust.
    // An existing drive-root child cannot be replaced with only create rights.
    // On directories below the root, prohibit new side-by-side modules as well.
    let file_writes = if directory && volume_root {
        0x0040
    } else {
        0x0156
    };
    mask & (0x500D_0000 | file_writes) != 0
}

pub(crate) fn system_directory() -> Option<OsString> {
    let mut path = [0u16; 260];
    // SAFETY: path has space for all the code units declared by the slice.
    let length = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    (length > 0 && length < path.len()).then(|| OsString::from_wide(&path[..length]))
}

#[cfg(test)]
mod tests {
    use super::{can_replace, system_directory, TrustedPaths};
    use std::path::{Path, PathBuf};

    #[test]
    fn file_writes_and_directory_child_removal_are_dangerous() {
        assert!(can_replace(0x0002, false, false));
        assert!(can_replace(0x0040, true, true));
        assert!(can_replace(0x0004_0000, true, false));
        assert!(can_replace(0x0004, true, false));
        assert!(!can_replace(0x0004, true, true));
        assert!(!can_replace(0x0020, false, false));
    }

    #[test]
    fn accepts_a_protected_absolute_executable_and_rejects_a_relative_path() {
        let trusted = TrustedPaths::for_current_user().expect("Windows user identity");
        let system32 = PathBuf::from(system_directory().expect("Windows system directory"));
        assert!(trusted.executable(&system32.join("cmd.exe")).is_some());
        assert!(trusted.executable(Path::new("cmd.exe")).is_none());
    }
}
