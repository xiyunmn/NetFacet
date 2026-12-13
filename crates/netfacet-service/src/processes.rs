use crate::{
    security::{process_path, process_times},
    win::*,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::Packaging::Appx::*,
        System::{Diagnostics::ToolHelp::*, Threading::*},
    },
    core::{PWSTR, Result},
};

pub struct Process {
    pub handle: Handle,
    pub key: ProcessKey,
    pub app: Option<AppIdentity>,
    pub relative_exe: Option<String>,
    pub exit_ticks: Option<i64>,
}
pub struct ProcessTable {
    pub processes: HashMap<ProcessKey, Process>,
}
impl Default for ProcessTable {
    fn default() -> Self {
        Self {
            processes: HashMap::new(),
        }
    }
}
impl ProcessTable {
    pub fn refresh_changed(&mut self, now: i64, changed: &HashSet<u32>) {
        for process in self.processes.values_mut() {
            if changed.contains(&process.key.pid) {
                process.refresh_exit(now);
            }
        }
        for &pid in changed {
            self.observe(pid);
        }
    }

    pub fn refresh(&mut self, now: i64) -> Result<()> {
        let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? });
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let first = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        if let Err(e) = first {
            if e.code().0 & 0xffff != ERROR_NO_MORE_FILES.0 as i32 {
                return Err(e);
            }
        } else {
            loop {
                if entry.th32ProcessID != 0 {
                    self.observe(entry.th32ProcessID);
                }
                match unsafe { Process32NextW(snapshot.0, &mut entry) } {
                    Ok(()) => {}
                    Err(e) if e.code().0 & 0xffff == ERROR_NO_MORE_FILES.0 as i32 => break,
                    Err(e) => return Err(e),
                }
            }
        }
        self.processes.retain(|_, p| {
            p.refresh_exit(now);
            p.exit_ticks.is_none_or(|end| now - unix_ms(end) <= 30_000)
        });
        Ok(())
    }
    pub fn observe(&mut self, pid: u32) {
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return;
        };
        let handle = Handle(handle);
        let Ok((start, exit_ticks)) = process_times(handle.0) else {
            return;
        };
        let key = ProcessKey {
            pid,
            start_time_utc: start,
        };
        if self.processes.contains_key(&key) {
            return;
        }
        let (app, relative_exe) = match identity(handle.0) {
            Ok((app, relative)) => (Some(app), relative),
            Err(_) => (None, None), // Explicit unresolved identity: ETW bytes remain Unattributed.
        };
        self.processes.insert(
            key,
            Process {
                handle,
                key,
                app,
                relative_exe,
                exit_ticks,
            },
        );
    }
}
impl Process {
    fn refresh_exit(&mut self, now: i64) {
        match process_times(self.handle.0) {
            Ok((_, exit)) => self.exit_ticks = exit,
            Err(_) => {
                self.exit_ticks
                    .get_or_insert((now + 11_644_473_600_000) * 10_000);
            }
        }
    }
}
fn identity(handle: HANDLE) -> Result<(AppIdentity, Option<String>)> {
    let path = process_path(handle)?;
    // Final path is used for identity even outside the product's protected installation.
    let path = crate::security::final_path(&path)?;
    let path_string = path.to_string_lossy().to_string();
    let mut family_length = 0;
    let status = unsafe { GetPackageFamilyName(handle, &mut family_length, None) };
    let (family, relative) = if status == ERROR_INSUFFICIENT_BUFFER {
        let mut family = vec![0u16; family_length as usize];
        unsafe {
            GetPackageFamilyName(handle, &mut family_length, Some(PWSTR(family.as_mut_ptr())))
                .ok()?;
        }
        let mut full_len = 0;
        let first = unsafe { GetPackageFullName(handle, &mut full_len, None) };
        if first != ERROR_INSUFFICIENT_BUFFER {
            return Err(crate::security::denied());
        }
        let mut full = vec![0u16; full_len as usize];
        unsafe {
            GetPackageFullName(handle, &mut full_len, Some(PWSTR(full.as_mut_ptr()))).ok()?;
        }
        let mut root_len = 0;
        let first = unsafe { GetPackagePathByFullName(pcw(&full), &mut root_len, None) };
        if first != ERROR_INSUFFICIENT_BUFFER {
            return Err(crate::security::denied());
        }
        let mut root = vec![0u16; root_len as usize];
        unsafe {
            GetPackagePathByFullName(pcw(&full), &mut root_len, Some(PWSTR(root.as_mut_ptr())))
                .ok()?;
        }
        let root = crate::security::final_path(Path::new(&string(&root)))?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| crate::security::denied())?
            .to_string_lossy()
            .to_string();
        (Some(string(&family)), Some(relative))
    } else if status.0 == 15700 {
        (None, None)
    }
    // APPMODEL_ERROR_NO_PACKAGE
    else {
        status.ok()?;
        return Err(crate::security::denied());
    };
    let app = AppIdentity {
        id: 0,
        display_name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        exe_path: Some(path_string),
        kind: if family.is_some() {
            AppKind::Store
        } else {
            AppKind::Desktop
        },
        msix_key: family,
    };
    Ok((app, relative))
}
