//! Per-user Windows startup management (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).
//!
//! Strict safety rules:
//! - NEVER writes to the registry on startup or because of a default preference.
//! - On startup, reads the ACTUAL registry state and exposes it honestly to the UI.
//! - Writes/deletes only on explicit requests from Settings or the installer.
//! - Uses an injectable `AutostartBackend` trait so unit/UI tests stay completely isolated and
//!   never touch the user's real Windows startup registry keys.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE_NAME: &str = "NetFacet";
pub const AUTOSTART_ARG: &str = "--autostart";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartStatus {
    /// Registered for the current user and pointing to this executable.
    Enabled { command: String },
    /// A `NetFacet` startup entry exists in HKCU Run, but points to a different path/arguments.
    EnabledOtherPath { command: String },
    /// No `NetFacet` startup entry exists in HKCU Run.
    Disabled,
    /// Could not query or modify HKCU Run.
    Unavailable(String),
}

impl AutostartStatus {
    pub fn is_enabled_for_current(&self) -> bool {
        matches!(self, Self::Enabled { .. })
    }

    pub fn is_any_enabled(&self) -> bool {
        matches!(self, Self::Enabled { .. } | Self::EnabledOtherPath { .. })
    }

    pub fn summary_text(&self) -> String {
        match self {
            Self::Enabled { .. } => "已为当前用户启用开机自启动（HKCU Run）".into(),
            Self::EnabledOtherPath { command } => {
                format!("启动项路径或参数不匹配（{command}），关闭后重新开启可更新")
            }
            Self::Disabled => "未启用（当前用户的 HKCU Run 无 NetFacet 启动项）".into(),
            Self::Unavailable(err) => format!("无法读取系统启动项状态：{err}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub command: String,
    pub expandable: bool,
}

impl AutostartEntry {
    fn literal(command: String) -> Self {
        Self {
            command,
            expandable: false,
        }
    }
}

pub trait AutostartBackend: Send + Sync {
    fn read_entry(&self) -> Result<Option<AutostartEntry>, String>;
    fn write_entry(&self, command: &AutostartEntry) -> Result<(), String>;
    fn delete_entry(&self) -> Result<(), String>;
}

/// Formats the canonical per-user Run command for `exe_path`.
pub fn format_run_command(exe_path: &Path) -> String {
    format!("\"{}\" {AUTOSTART_ARG}", exe_path.display())
}

fn commands_match_exe(registered: &str, expected_exe: &Path) -> bool {
    let Some((exe, arg)) = registered.trim().rsplit_once(' ') else {
        return false;
    };
    arg == AUTOSTART_ARG && exe.eq_ignore_ascii_case(&format!("\"{}\"", expected_exe.display()))
}

#[derive(Clone)]
pub struct AutostartController {
    backend: Arc<dyn AutostartBackend>,
    expected_exe: PathBuf,
}

impl AutostartController {
    pub fn new(backend: Arc<dyn AutostartBackend>, expected_exe: PathBuf) -> Self {
        Self {
            backend,
            expected_exe,
        }
    }

    /// Production controller backed by real Windows `HKCU\...\Run`.
    pub fn system_default() -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("netfacet-app.exe"));
        #[cfg(windows)]
        let backend: Arc<dyn AutostartBackend> = Arc::new(WindowsRegistryAutostart);
        #[cfg(not(windows))]
        let backend: Arc<dyn AutostartBackend> = Arc::new(UnsupportedAutostart);
        Self::new(backend, exe)
    }

    /// Isolated in-memory controller for unit and headless UI tests (never touches real Registry).
    pub fn in_memory(initial: Option<String>, expected_exe: PathBuf) -> Self {
        Self::new(Arc::new(MemoryAutostart::new(initial)), expected_exe)
    }

    /// Reads the real startup state without modifying anything.
    pub fn query_status(&self) -> AutostartStatus {
        match self
            .backend
            .read_entry()
            .map(|entry| entry.map(|v| v.command))
        {
            Ok(None) => AutostartStatus::Disabled,
            Ok(Some(cmd)) if cmd.trim().is_empty() => AutostartStatus::Disabled,
            Ok(Some(cmd)) => {
                if commands_match_exe(&cmd, &self.expected_exe) {
                    AutostartStatus::Enabled { command: cmd }
                } else {
                    AutostartStatus::EnabledOtherPath { command: cmd }
                }
            }
            Err(err) => AutostartStatus::Unavailable(err),
        }
    }

    /// Explicitly enables or disables the per-user startup entry, then re-reads actual state.
    pub fn set_enabled(&self, enabled: bool) -> Result<AutostartStatus, String> {
        if enabled {
            let cmd = format_run_command(&self.expected_exe);
            self.backend.write_entry(&AutostartEntry::literal(cmd))?;
        } else {
            self.backend.delete_entry()?;
        }
        Ok(self.query_status())
    }

    /// Roll back the exact prior Run command/type if saving the associated user preference fails.
    pub fn enable_with_commit(
        &self,
        commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<AutostartStatus, String> {
        let previous = self.backend.read_entry()?;
        self.backend
            .write_entry(&AutostartEntry::literal(format_run_command(
                &self.expected_exe,
            )))?;
        if let Err(save_error) = commit() {
            let rollback = match previous {
                Some(entry) => self.backend.write_entry(&entry),
                None => self.backend.delete_entry(),
            };
            return match rollback {
                Ok(()) => Err(save_error),
                Err(error) => Err(format!("{save_error}；启动项回滚失败：{error}")),
            };
        }
        Ok(self.query_status())
    }
}

pub struct MemoryAutostart {
    value: Mutex<Option<AutostartEntry>>,
}

impl MemoryAutostart {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            value: Mutex::new(initial.map(AutostartEntry::literal)),
        }
    }
}

impl AutostartBackend for MemoryAutostart {
    fn read_entry(&self) -> Result<Option<AutostartEntry>, String> {
        Ok(self.value.lock().unwrap().clone())
    }

    fn write_entry(&self, command: &AutostartEntry) -> Result<(), String> {
        *self.value.lock().unwrap() = Some(command.clone());
        Ok(())
    }

    fn delete_entry(&self) -> Result<(), String> {
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}

#[cfg(not(windows))]
struct UnsupportedAutostart;

#[cfg(not(windows))]
impl AutostartBackend for UnsupportedAutostart {
    fn read_entry(&self) -> Result<Option<AutostartEntry>, String> {
        Err("非 Windows 平台不支持开机自启动注册表".into())
    }

    fn write_entry(&self, _command: &AutostartEntry) -> Result<(), String> {
        Err("非 Windows 平台不支持开机自启动注册表".into())
    }

    fn delete_entry(&self) -> Result<(), String> {
        Err("非 Windows 平台不支持开机自启动注册表".into())
    }
}

#[cfg(windows)]
struct WindowsRegistryAutostart;

#[cfg(windows)]
impl WindowsRegistryAutostart {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
}

#[cfg(windows)]
impl AutostartBackend for WindowsRegistryAutostart {
    fn read_entry(&self) -> Result<Option<AutostartEntry>, String> {
        use windows::{
            Win32::{
                Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
                System::Registry::*,
            },
            core::PCWSTR,
        };
        let subkey = Self::wide(RUN_SUBKEY);
        let name = Self::wide(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        let open_err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if open_err == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if open_err != ERROR_SUCCESS {
            return Err(format!("打开 HKCU Run 失败（错误 {}）", open_err.0));
        }

        let mut reg_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if q1 == ERROR_FILE_NOT_FOUND {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return Ok(None);
        }
        if q1 != ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return Err(format!("读取 HKCU Run 失败（错误 {}）", q1.0));
        }
        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return Err(format!("HKCU Run 值类型异常（{}）", reg_type.0));
        }

        let mut buf = vec![0u16; (byte_len as usize / 2).saturating_add(1)];
        let mut out_len = (buf.len() * 2) as u32;
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr().cast::<u8>()),
                Some(&mut out_len),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if q2 != ERROR_SUCCESS {
            return Err(format!("读取 HKCU Run 内容失败（错误 {}）", q2.0));
        }
        let u16_len = (out_len as usize / 2).min(buf.len());
        let nul = buf[..u16_len]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(u16_len);
        Ok(Some(AutostartEntry {
            command: String::from_utf16_lossy(&buf[..nul]),
            expandable: reg_type == REG_EXPAND_SZ,
        }))
    }

    fn write_entry(&self, command: &AutostartEntry) -> Result<(), String> {
        use windows::{
            Win32::{Foundation::ERROR_SUCCESS, System::Registry::*},
            core::PCWSTR,
        };
        let subkey = Self::wide(RUN_SUBKEY);
        let name = Self::wide(RUN_VALUE_NAME);
        let val = Self::wide(&command.command);
        let mut hkey = HKEY::default();
        let open_err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if open_err != ERROR_SUCCESS {
            return Err(format!("打开/创建 HKCU Run 失败（错误 {}）", open_err.0));
        }
        let bytes = unsafe { std::slice::from_raw_parts(val.as_ptr().cast::<u8>(), val.len() * 2) };
        let set_err = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                Some(0),
                if command.expandable {
                    REG_EXPAND_SZ
                } else {
                    REG_SZ
                },
                Some(bytes),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if set_err != ERROR_SUCCESS {
            return Err(format!("写入开机自启动项失败（错误 {}）", set_err.0));
        }
        Ok(())
    }

    fn delete_entry(&self) -> Result<(), String> {
        use windows::{
            Win32::{
                Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
                System::Registry::*,
            },
            core::PCWSTR,
        };
        let subkey = Self::wide(RUN_SUBKEY);
        let name = Self::wide(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        let open_err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_err == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_err != ERROR_SUCCESS {
            return Err(format!("打开 HKCU Run 失败（错误 {}）", open_err.0));
        }
        let del_err = unsafe { RegDeleteValueW(hkey, PCWSTR(name.as_ptr())) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if del_err != ERROR_SUCCESS && del_err != ERROR_FILE_NOT_FOUND {
            return Err(format!("删除开机自启动项失败（错误 {}）", del_err.0));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_preference_commit_restores_absent_or_existing_startup_value() {
        for previous in [
            None,
            Some(AutostartEntry {
                command: r#""%ProgramFiles%\Old\app.exe" --previous"#.into(),
                expandable: true,
            }),
        ] {
            let backend = Arc::new(MemoryAutostart {
                value: Mutex::new(previous.clone()),
            });
            let ctrl = AutostartController::new(
                backend.clone(),
                PathBuf::from(r"E:\Apps\NetFacet\netfacet-app.exe"),
            );
            assert!(
                ctrl.enable_with_commit(|| Err("preference file is locked".into()))
                    .is_err()
            );
            assert_eq!(backend.read_entry().unwrap(), previous);
            assert!(
                ctrl.enable_with_commit(|| Ok(()))
                    .unwrap()
                    .is_enabled_for_current()
            );
        }
    }

    #[test]
    fn autostart_reads_actual_state_and_toggles_only_when_explicit() {
        let exe = PathBuf::from(r"C:\Program Files\NetFacet\netfacet-app.exe");
        let ctrl = AutostartController::in_memory(None, exe.clone());
        assert_eq!(ctrl.query_status(), AutostartStatus::Disabled);

        let enabled = ctrl.set_enabled(true).unwrap();
        assert_eq!(
            enabled,
            AutostartStatus::Enabled {
                command: r#""C:\Program Files\NetFacet\netfacet-app.exe" --autostart"#.into()
            }
        );

        let disabled = ctrl.set_enabled(false).unwrap();
        assert_eq!(disabled, AutostartStatus::Disabled);

        for command in [
            r#""D:\OldBuild\netfacet-app.exe" --autostart"#,
            r#""C:\Program Files\NetFacet\netfacet-app.exe""#,
            r#""C:\Program Files\NetFacet\netfacet-app.exe" --start-hidden"#,
        ] {
            let other = AutostartController::in_memory(Some(command.into()), exe.clone());
            assert!(matches!(
                other.query_status(),
                AutostartStatus::EnabledOtherPath { .. }
            ));
        }
    }
}
