//! Production trust is anchored in the SCM image and administrator-protected files, never cwd.
use crate::win::*;
use std::{
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::{Pipes::*, Services::*, Threading::*},
    },
    core::{Error, HRESULT, PWSTR, Result},
};

pub const PIPE_SDDL: &str = "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00120083;;;IU)";
pub const DATA_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
pub const CLIENT_ACCESS: u32 = 0x0012_0083;

struct OwnedAcl(*mut ACL);
impl Drop for OwnedAcl {
    fn drop(&mut self) {
        unsafe {
            LocalFree(Some(HLOCAL(self.0.cast())));
        }
    }
}

fn with_interactive_identity_query(old: *const ACL) -> Result<OwnedAcl> {
    if old.is_null() {
        return Err(denied());
    }
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = sid.len() as u32;
    let sid = PSID(sid.as_mut_ptr().cast());
    unsafe {
        CreateWellKnownSid(WinInteractiveSid, None, Some(sid), &mut size)?;
    }
    let access = EXPLICIT_ACCESS_W {
        grfAccessPermissions: PROCESS_QUERY_LIMITED_INFORMATION.0,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: PWSTR(sid.0.cast()),
            ..Default::default()
        },
    };
    let mut acl = std::ptr::null_mut();
    unsafe {
        SetEntriesInAclW(Some(&[access]), Some(old), &mut acl).ok()?;
    }
    Ok(OwnedAcl(acl))
}

/// Standard interactive clients must be able to verify this service's PID, image and lifetime.
/// Grant only process metadata queries; retain the existing owner, DACL and all other rights.
pub fn allow_interactive_identity_query() -> Result<()> {
    let process = unsafe { GetCurrentProcess() };
    let mut acl = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut acl),
            None,
            Some(&mut sd),
        )
        .ok()?;
    }
    let _sd = Descriptor(sd);
    let merged = with_interactive_identity_query(acl)?;
    unsafe {
        SetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(merged.0),
            None,
        )
        .ok()
    }
}

pub fn denied() -> Error {
    Error::from_hresult(HRESULT(0x80070005u32 as i32))
}

pub struct Descriptor(pub PSECURITY_DESCRIPTOR);
impl Descriptor {
    pub fn new(sddl: &str) -> Result<Self> {
        let text = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                pcw(&text),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
        }
        Ok(Self(sd))
    }
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

fn sid_string(sid: PSID) -> Result<String> {
    let mut out = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(sid, &mut out)?;
        let value = out.to_string()?;
        let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        Ok(value)
    }
}
fn privileged_owner(sid: &str) -> bool {
    matches!(
        sid,
        "S-1-5-18"
            | "S-1-5-32-544"
            | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    )
}

/// Fail closed on unknown allow-ACE layouts; no writable development-directory exception.
fn is_dos_volume_root(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts.next().is_none()
}

fn protected_acl(path: &Path, leaf: bool) -> Result<()> {
    let name = wide(path.to_str().ok_or_else(denied)?);
    let mut owner = PSID::default();
    let mut acl = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetNamedSecurityInfoW(
            pcw(&name),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut acl),
            None,
            &mut sd,
        )
        .ok()?;
    }
    let _sd = Descriptor(sd);
    validate_acl(owner, acl, leaf, !leaf && is_dos_volume_root(path))
}
fn validate_acl(owner: PSID, acl: *const ACL, leaf: bool, volume_root: bool) -> Result<()> {
    if acl.is_null() || !privileged_owner(&sid_string(owner)?) {
        return Err(denied());
    }
    // Ancestors must not permit replacing descendants. Leaf directory/file must also reject writes.
    let mut forbidden =
        0x1000_0000u32 | 0x4000_0000 | 0x000d_0040 | if leaf { 0x0000_0116 } else { 0 };
    // A DOS volume root itself cannot be renamed/deleted. This does not relax
    // DELETE_CHILD, ownership or ACL modification rights, nor any ordinary ancestor.
    if volume_root && !leaf {
        forbidden &= !0x0001_0000;
    }
    unsafe {
        for index in 0..(*acl).AceCount {
            let mut raw = std::ptr::null_mut();
            GetAce(acl, u32::from(index), &mut raw)?;
            let header = &*raw.cast::<ACE_HEADER>();
            // Creator Owner templates describe children, not access to this object.
            if header.AceFlags & INHERIT_ONLY_ACE.0 as u8 != 0 {
                continue;
            }
            if matches!(header.AceType, 0 | 5 | 9 | 11) {
                if header.AceType != 0 {
                    return Err(denied());
                }
                let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
                if ace.Mask & forbidden != 0 {
                    let sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
                    if !privileged_owner(&sid_string(sid)?) {
                        return Err(denied());
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_process_identity_grant_is_metadata_only() {
        let descriptor = Descriptor::new("O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)").unwrap();
        let mut present = windows::core::BOOL::default();
        let mut defaulted = windows::core::BOOL::default();
        let mut acl = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted)
                .unwrap();
        }
        let granted = with_interactive_identity_query(acl).unwrap();
        let mut masks = Vec::new();
        unsafe {
            for i in 0..(*granted.0).AceCount {
                let mut raw = std::ptr::null_mut();
                GetAce(granted.0, i as u32, &mut raw).unwrap();
                let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
                let sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
                masks.push((sid_string(sid).unwrap(), ace.Mask));
            }
        }
        assert!(masks.contains(&("S-1-5-4".into(), PROCESS_QUERY_LIMITED_INFORMATION.0)));
        assert_eq!(masks.iter().filter(|(sid, _)| sid == "S-1-5-4").count(), 1);
        assert!(masks.contains(&("S-1-5-18".into(), 0x1000_0000)));
        assert!(masks.contains(&("S-1-5-32-544".into(), 0x1000_0000)));
    }
    fn check(sddl: &str, leaf: bool) -> Result<()> {
        check_location(sddl, leaf, false)
    }
    fn check_location(sddl: &str, leaf: bool, volume_root: bool) -> Result<()> {
        let descriptor = Descriptor::new(sddl)?;
        let mut owner = PSID::default();
        let mut defaulted = windows::core::BOOL::default();
        let mut present = windows::core::BOOL::default();
        let mut acl = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted)?;
            GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted)?;
        }
        if !present.as_bool() {
            return Err(denied());
        }
        validate_acl(owner, acl, leaf, volume_root)
    }
    #[test]
    fn inheritance_templates_and_ancestor_creation_do_not_grant_target_replacement() {
        let template = "O:SYD:P(A;OICIIO;GA;;;CO)(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x4;;;BU)";
        assert!(check(template, false).is_ok());
        assert!(check(template, true).is_err());
        for mask in [0x40, 0x10000, 0x40000, 0x80000, 0x10000000, 0x40000000] {
            assert!(check(&format!("O:SYD:P(A;;FA;;;SY)(A;;0x{mask:x};;;BU)"), false).is_err());
        }
        assert!(check("O:SYD:P(A;;FA;;;SY)(A;;0x2;;;BU)", true).is_err());
        assert!(check("O:SYD:P(A;OICIIO;GA;;;CO)(A;;FA;;;SY)(A;;FR;;;BU)", true).is_ok());
    }
    #[test]
    fn installed_windows_paths_pass_read_only_real_acl_checks() {
        assert!(protected_acl(Path::new("C:\\ProgramData"), false).is_ok());
        assert!(protected_acl(Path::new("C:\\ProgramData"), true).is_err());
        assert!(protected_path(Path::new("C:\\Program Files")).is_ok());
        assert!(protected_path(Path::new("C:\\Windows\\System32\\notepad.exe")).is_ok());
        assert!(protected_path(&std::env::temp_dir()).is_err());
        if let Some(root) = std::env::var_os("NETFACET_INSTALL_TRUST_FIXTURE") {
            for file in ["netfacet-app.exe", "netfacet-service.exe"] {
                assert!(protected_path(&PathBuf::from(&root).join(file)).is_ok());
            }
        }
    }

    #[test]
    fn volume_root_delete_exception_does_not_allow_subtree_replacement() {
        for path in [r"E:\", r"\\?\E:\"] {
            assert!(is_dos_volume_root(Path::new(path)));
        }
        for path in [
            r"E:",
            r"E:\Apps",
            r"\\server\share\",
            r"\\?\UNC\server\share\",
            r"\\?\Volume{abc}\",
        ] {
            assert!(!is_dos_volume_root(Path::new(path)));
        }
        let delete_only = "O:SYD:P(A;;FA;;;SY)(A;OICIIO;GA;;;AU)(A;;0x1301bf;;;AU)";
        assert!(check_location(delete_only, false, true).is_ok());
        assert!(check_location(delete_only, false, false).is_err());
        assert!(check_location(delete_only, true, true).is_err());
        for mask in [0x40, 0x40000, 0x80000, 0x10000000, 0x40000000] {
            let sddl = format!("O:SYD:P(A;;FA;;;SY)(A;;0x{mask:x};;;AU)");
            assert!(check_location(&sddl, false, true).is_err());
        }
        assert!(check_location("O:BUD:P(A;;FR;;;BU)", false, true).is_err());
    }
}

pub fn final_path(path: &Path) -> Result<PathBuf> {
    let text = wide(path.to_str().ok_or_else(denied)?);
    let file = Handle(unsafe {
        CreateFileW(
            pcw(&text),
            FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )?
    });
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetFinalPathNameByHandleW(file.0, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(Error::from_thread());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}
pub fn protected_path(path: &Path) -> Result<PathBuf> {
    let final_name = final_path(path)?;
    // Reject redirection through junctions/symlinks, including an attacker-created ProgramData tree.
    let expected = netfacet_core::identity::normalize_path(&format!(
        "{}\\trust-check.exe",
        path.to_string_lossy().trim_end_matches('\\')
    ))
    .map_err(|_| denied())?;
    let resolved = netfacet_core::identity::normalize_path(&format!(
        "{}\\trust-check.exe",
        final_name.to_string_lossy().trim_end_matches('\\')
    ))
    .map_err(|_| denied())?;
    if expected != resolved {
        return Err(denied());
    }
    for (index, ancestor) in final_name.ancestors().enumerate() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        // The target must reject content writes. Ancestors need only prevent replacement of the
        // existing protected subtree: creating an unrelated ProgramData child is harmless.
        protected_acl(ancestor, index == 0)?;
    }
    Ok(final_name)
}
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

pub fn process_path(process: HANDLE) -> Result<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )?;
    }
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}
pub fn process_times(process: HANDLE) -> Result<(i64, Option<i64>)> {
    let (mut start, mut end, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe {
        GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user)?;
    }
    Ok((ticks(start), (ticks(end) != 0).then_some(ticks(end))))
}
fn token(process: HANDLE) -> Result<Handle> {
    let mut handle = HANDLE::default();
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut handle)?;
    }
    Ok(Handle(handle))
}
fn token_value<T: Copy>(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<T> {
    let mut value: T = unsafe { zeroed() };
    let mut len = 0;
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some((&mut value as *mut T).cast()),
            size_of::<T>() as u32,
            &mut len,
        )?;
    }
    Ok(value)
}
fn token_sid(token: HANDLE) -> Result<String> {
    let mut buf = [0u64; 256];
    let mut needed = 0;
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(&buf) as u32,
            &mut needed,
        )?;
        sid_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

pub struct ClientIdentity {
    /// Keep the process handle alive, so a reused PID cannot replace this connection's identity.
    pub process: Handle,
    pub key: netfacet_protocol::ProcessKey,
    pub session: u32,
    pub user_sid: String,
    pub authentication_id: LUID,
}
impl ClientIdentity {
    pub fn open(pipe: HANDLE, trusted_app: &Path) -> Result<Self> {
        let mut pid = 0;
        unsafe {
            GetNamedPipeClientProcessId(pipe, &mut pid)?;
        }
        let process =
            Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
        let path = protected_path(&process_path(process.0)?)?;
        if !same_path(&path, trusted_app) {
            return Err(denied());
        }
        let (start, exit) = process_times(process.0)?;
        if exit.is_some() {
            return Err(denied());
        }
        let t = token(process.0)?;
        let stats: TOKEN_STATISTICS = token_value(t.0, TokenStatistics)?;
        Ok(Self {
            key: netfacet_protocol::ProcessKey {
                pid,
                start_time_utc: start,
            },
            session: token_value(t.0, TokenSessionId)?,
            user_sid: token_sid(t.0)?,
            authentication_id: stats.AuthenticationId,
            process,
        })
    }
    /// Call only after a complete read, on that same thread; impersonation never escapes this call.
    pub fn permissions(&self, pipe: HANDLE) -> Result<netfacet_protocol::Permissions> {
        unsafe {
            ImpersonateNamedPipeClient(pipe)?;
        }
        struct Revert;
        impl Drop for Revert {
            fn drop(&mut self) {
                if unsafe { RevertToSelf() }.is_err() {
                    std::process::abort();
                }
            }
        }
        let _revert = Revert;
        let mut raw = HANDLE::default();
        unsafe {
            OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut raw)?;
        }
        let t = Handle(raw);
        let stats: TOKEN_STATISTICS = token_value(t.0, TokenStatistics)?;
        let impersonation: SECURITY_IMPERSONATION_LEVEL =
            token_value(t.0, TokenImpersonationLevel)?;
        if self.session != token_value::<u32>(t.0, TokenSessionId)?
            || self.user_sid != token_sid(t.0)?
            || self.authentication_id.LowPart != stats.AuthenticationId.LowPart
            || self.authentication_id.HighPart != stats.AuthenticationId.HighPart
            || impersonation.0 < SecurityIdentification.0
            || process_times(self.process.0)?.1.is_some()
        {
            return Err(denied());
        }
        let mut interactive_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut interactive_len = interactive_sid.len() as u32;
        unsafe {
            CreateWellKnownSid(
                WinInteractiveSid,
                None,
                Some(PSID(interactive_sid.as_mut_ptr().cast())),
                &mut interactive_len,
            )?;
        }
        let mut interactive = windows::core::BOOL::default();
        unsafe {
            CheckTokenMembership(
                Some(t.0),
                PSID(interactive_sid.as_mut_ptr().cast()),
                &mut interactive,
            )?;
        }
        if self.user_sid != "S-1-5-18" && (!interactive.as_bool() || self.session == 0) {
            return Err(denied());
        }
        let elevated: TOKEN_ELEVATION = token_value(t.0, TokenElevation)?;
        // Elevation is checked on the impersonated token; group membership alone is insufficient.
        let mut admin_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut len = admin_sid.len() as u32;
        unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                None,
                Some(PSID(admin_sid.as_mut_ptr().cast())),
                &mut len,
            )?;
        }
        let mut admin = windows::core::BOOL::default();
        unsafe {
            CheckTokenMembership(Some(t.0), PSID(admin_sid.as_mut_ptr().cast()), &mut admin)?;
        }
        Ok(netfacet_protocol::Permissions {
            read: true,
            manage_machine: self.user_sid == "S-1-5-18"
                || (elevated.TokenIsElevated != 0 && admin.as_bool()),
        })
    }
}

struct ScHandle(SC_HANDLE);
impl Drop for ScHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}
pub fn scm_process() -> Result<(u32, PathBuf)> {
    let manager = ScHandle(unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT)? });
    let name = wide("NetFacetService");
    let service = ScHandle(unsafe {
        OpenServiceW(
            manager.0,
            pcw(&name),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        )?
    });
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut len = 0;
    unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            Some(std::slice::from_raw_parts_mut(
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>(),
            )),
            &mut len,
        )?;
    }
    // QueryServiceConfigW accepts at most 8 KiB, including its variable-length strings.
    let mut bytes = vec![0u64; 8192 / size_of::<u64>()];
    unsafe {
        QueryServiceConfigW(
            service.0,
            Some(bytes.as_mut_ptr().cast()),
            size_of_val(bytes.as_slice()) as u32,
            &mut len,
        )?;
        let config = &*bytes.as_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        if config.dwServiceType != SERVICE_WIN32_OWN_PROCESS
            || !config
                .lpServiceStartName
                .to_string()?
                .eq_ignore_ascii_case("LocalSystem")
        {
            return Err(denied());
        }
        let command = config.lpBinaryPathName.to_string()?;
        // Installer must register one quoted absolute EXE with no arbitrary command-line suffix.
        let path = command
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(&command);
        if path.contains('"') || !Path::new(path).is_absolute() {
            return Err(denied());
        }
        Ok((status.dwProcessId, protected_path(Path::new(path))?))
    }
}
pub fn trusted_installation() -> Result<(PathBuf, PathBuf)> {
    let (pid, registered) = scm_process()?;
    let current = protected_path(&process_path(unsafe { GetCurrentProcess() })?)?;
    if pid != std::process::id()
        || !same_path(&registered, &current)
        || token_sid(token(unsafe { GetCurrentProcess() })?.0)? != "S-1-5-18"
    {
        return Err(denied());
    }
    let app = protected_path(
        &current
            .parent()
            .ok_or_else(denied)?
            .join("netfacet-app.exe"),
    )?;
    Ok((current, app))
}
/// Frontend can reuse this after opening with CLIENT_ACCESS; the service never trusts its own pipe name.
pub fn verify_server(pipe: HANDLE) -> Result<()> {
    let mut pid = 0;
    unsafe {
        GetNamedPipeServerProcessId(pipe, &mut pid)?;
    }
    let (registered_pid, registered_path) = scm_process()?;
    if pid == 0 || pid != registered_pid {
        return Err(denied());
    }
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
    if !same_path(
        &protected_path(&process_path(process.0)?)?,
        &registered_path,
    ) || process_times(process.0)?.1.is_some()
        || scm_process()?.0 != pid
    {
        return Err(denied());
    }
    Ok(())
}
