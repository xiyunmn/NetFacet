//! Windows AppContainer / MSIX Package SID derivation via `userenv.dll`.
//!
//! Mirrors `NetFacetService`'s firewall validation contract: Windows Firewall `PackageSid`
//! targets MUST be canonical `S-1-15-2-...` SIDs derived from a verified MSIX Package Family
//! Name, NEVER the raw family name string.

use netfacet_view_logic::pages_logic::is_valid_package_sid;

/// Derives the canonical Windows AppContainer Package SID (`S-1-15-2-...`) from a verified
/// MSIX Package Family Name using Win32 `DeriveAppContainerSidFromAppContainerName`.
pub fn derive_package_sid_from_family(family: &str) -> Result<String, String> {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return Err("MSIX 包家族名为空，无法派生 Package SID".into());
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_whitespace) {
        return Err("MSIX 包家族名包含非法空白或 NUL 字符".into());
    }
    let sid = derive_platform(trimmed)?;
    if !is_valid_package_sid(&sid) {
        return Err(format!("派生结果不是有效的 AppContainer Package SID：{sid}"));
    }
    Ok(sid)
}

#[cfg(windows)]
fn derive_platform(family: &str) -> Result<String, String> {
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::{Authorization::ConvertSidToStringSidW, FreeSid, PSID},
        },
        core::{PCWSTR, PWSTR},
    };

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn DeriveAppContainerSidFromAppContainerName(
            pszappcontainername: PCWSTR,
            ppsidappcontainersid: *mut PSID,
        ) -> i32;
    }

    let wide: Vec<u16> = family.encode_utf16().chain(Some(0)).collect();
    let mut psid = PSID::default();
    let hr = unsafe {
        DeriveAppContainerSidFromAppContainerName(PCWSTR(wide.as_ptr()), &mut psid)
    };
    if hr < 0 || psid.0.is_null() {
        return Err(format!(
            "WinAPI 派生 Package SID 失败（HRESULT 0x{:08x}）",
            hr as u32
        ));
    }

    struct SidGuard(PSID);
    impl Drop for SidGuard {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                unsafe {
                    let _ = FreeSid(self.0);
                }
            }
        }
    }
    let _sid_guard = SidGuard(psid);

    let mut sid_pwstr = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(psid, &mut sid_pwstr)
            .map_err(|e| format!("ConvertSidToStringSidW 失败：{e}"))?;
    }

    struct LocalMemGuard(*mut std::ffi::c_void);
    impl Drop for LocalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0)));
                }
            }
        }
    }
    let _mem_guard = LocalMemGuard(sid_pwstr.0.cast());

    let sid = unsafe { sid_pwstr.to_string() }
        .map_err(|e| format!("解码 Package SID 字符串失败：{e}"))?;
    Ok(sid)
}

#[cfg(not(windows))]
fn derive_platform(_family: &str) -> Result<String, String> {
    Err("当前非 Windows 平台，无法调用 WinAPI 派生 Package SID".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_invalid_family_names() {
        assert!(derive_package_sid_from_family("").is_err());
        assert!(derive_package_sid_from_family("   ").is_err());
        assert!(derive_package_sid_from_family("bad family").is_err());
        assert!(derive_package_sid_from_family("bad\0family").is_err());
    }

    #[test]
    #[cfg(windows)]
    fn derives_deterministic_valid_appcontainer_sid_via_winapi() {
        let family = "Microsoft.WindowsTerminal_8wekyb3d8bbwe";
        let sid1 = derive_package_sid_from_family(family).expect("derive SID");
        let sid2 = derive_package_sid_from_family(family).expect("derive SID again");
        assert_eq!(sid1, sid2, "Package SID derivation must be deterministic");
        assert!(
            sid1.starts_with("S-1-15-2-"),
            "derived SID must use AppContainer S-1-15-2 prefix, got: {sid1}"
        );
        assert!(is_valid_package_sid(&sid1));
        assert_ne!(sid1, family, "derived SID must never be raw MSIX family string");

        let other = derive_package_sid_from_family("Microsoft.WindowsStore_8wekyb3d8bbwe")
            .expect("derive second SID");
        assert_ne!(sid1, other);
        assert!(is_valid_package_sid(&other));
    }
}
