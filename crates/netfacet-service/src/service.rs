use crate::{
    security::{self, Descriptor},
    win::*,
};
use std::{
    io::Write,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};
use windows::{
    Win32::{Foundation::*, Storage::FileSystem::*, System::Services::*},
    core::{PWSTR, Result},
};
static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();
pub fn log(message: &str) {
    if let Some(file) = LOG.get() {
        if let Err(e) = writeln!(file.lock().unwrap(), "{} {message}", now_ms()) {
            eprintln!("service.log write failed: {e}");
        }
    } else {
        eprintln!("{message}");
    }
}
#[derive(Default)]
struct Control {
    stop: Arc<AtomicBool>,
    phase: AtomicU32,
    failed_worker: OnceLock<&'static str>,
}

impl Control {
    // Called from the existing pipe accept loop, including its bounded idle waits.
    fn stopping(&self, finished: Option<&'static str>) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return true;
        }
        let Some(worker) = finished else {
            return false;
        };
        if !self.stop.swap(true, Ordering::AcqRel) {
            self.phase.store(2, Ordering::Release);
            let _ = self.failed_worker.set(worker);
            log(&format!("Critical worker exited unexpectedly: {worker}"));
        }
        true
    }

    fn exit_code(&self, result: Result<()>) -> u32 {
        if self.failed_worker.get().is_some() {
            ERROR_PROCESS_ABORTED.0
        } else {
            result.err().map_or(0, |e| e.code().0 as u32)
        }
    }
}
unsafe extern "system" fn control(
    code: u32,
    _event: u32,
    _data: *mut std::ffi::c_void,
    context: *mut std::ffi::c_void,
) -> u32 {
    let state = unsafe { &*context.cast::<Control>() };
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            state.stop.store(true, Ordering::Release);
            state.phase.store(2, Ordering::Release);
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}
fn data_directory() -> Result<()> {
    let sd = Descriptor::new(security::DATA_SDDL)?;
    let sa = sd.attributes();
    for name in [
        "C:\\ProgramData\\NetFacet",
        "C:\\ProgramData\\NetFacet\\Logs",
    ] {
        let path = wide(name);
        if let Err(e) = unsafe { CreateDirectoryW(pcw(&path), Some(&sa)) } {
            if e.code().0 & 0xffff != ERROR_ALREADY_EXISTS.0 as i32 {
                return Err(e);
            }
        }
        // Existing directories must already be protected. Never silently take over an attacker-created tree.
        security::protected_path(std::path::Path::new(name))?;
    }
    for name in [
        "C:\\ProgramData\\NetFacet\\data.db",
        "C:\\ProgramData\\NetFacet\\data.db-wal",
        "C:\\ProgramData\\NetFacet\\data.db-shm",
        "C:\\ProgramData\\NetFacet\\Logs\\service.log",
    ] {
        if std::path::Path::new(name)
            .try_exists()
            .map_err(|_| security::denied())?
        {
            security::protected_path(std::path::Path::new(name))?;
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("C:\\ProgramData\\NetFacet\\Logs\\service.log")
        .map_err(|e| {
            windows::core::Error::from_hresult(crate::win::hresult(
                e.raw_os_error().unwrap_or(5) as u32
            ))
        })?;
    let _ = LOG.set(Mutex::new(file));
    Ok(())
}
unsafe extern "system" fn entry(_argc: u32, _argv: *mut PWSTR) {
    let state = Box::<Control>::default();
    let pointer = Box::into_raw(state);
    let name = wide("NetFacetService");
    let handle = match unsafe {
        RegisterServiceCtrlHandlerExW(pcw(&name), Some(control), Some(pointer.cast()))
    } {
        Ok(h) => h,
        Err(e) => {
            log(&format!("RegisterServiceCtrlHandlerEx failed: {e}"));
            unsafe {
                drop(Box::from_raw(pointer));
            }
            return;
        }
    };
    let address = pointer as usize;
    let status_handle = handle.0 as usize;
    let updater = std::thread::spawn(move || {
        let mut checkpoint = 0;
        loop {
            let state = unsafe { &*(address as *const Control) };
            let phase = state.phase.load(Ordering::Acquire);
            checkpoint += 1;
            let status = SERVICE_STATUS {
                dwServiceType: SERVICE_WIN32_OWN_PROCESS,
                dwCurrentState: match phase {
                    0 => SERVICE_START_PENDING,
                    1 => SERVICE_RUNNING,
                    _ => SERVICE_STOP_PENDING,
                },
                dwControlsAccepted: if phase == 1 {
                    SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
                } else {
                    0
                },
                dwWin32ExitCode: 0,
                dwServiceSpecificExitCode: 0,
                dwCheckPoint: if phase == 1 { 0 } else { checkpoint },
                dwWaitHint: if phase == 1 { 0 } else { 15_000 },
            };
            if let Err(e) =
                unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(status_handle as *mut _), &status) }
            {
                log(&format!("SCM status update failed: {e}"));
            }
            if phase == 3 {
                break;
            }
            std::thread::park_timeout(Duration::from_secs(1));
        }
    });
    let result = (|| -> Result<()> {
        let (_, app) = security::trusted_installation()?;
        data_directory()?;
        security::allow_interactive_identity_query()?;
        let mut server = crate::pipe::Server::new(app)?;
        let control = unsafe { &*pointer };
        let mut runtime = crate::runtime::Runtime::start(control.stop.clone())?;
        control.phase.store(1, Ordering::Release);
        let result = server.run(runtime.shared.clone(), || {
            control.stopping(runtime.finished_worker())
        });
        control.phase.store(2, Ordering::Release);
        runtime.shutdown();
        result
    })();
    if let Err(e) = &result {
        log(&format!("Service failed: {e}"));
    }
    unsafe { &*pointer }.phase.store(3, Ordering::Release);
    updater.thread().unpark();
    let _ = updater.join();
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: SERVICE_STOPPED,
        dwControlsAccepted: 0,
        dwWin32ExitCode: unsafe { &*pointer }.exit_code(result),
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    if let Err(e) = unsafe { SetServiceStatus(handle, &status) } {
        log(&format!("Final SCM status failed: {e}"));
    }
    unsafe {
        drop(Box::from_raw(pointer));
    }
}
pub fn dispatch() -> Result<()> {
    let mut name = wide("NetFacetService");
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(entry),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_loss_stops_the_service_and_preserves_the_first_failure() {
        let state = Control::default();
        state.phase.store(1, Ordering::Release);
        assert!(!state.stopping(None));
        assert!(state.stopping(Some("sampler")));
        assert!(state.stop.load(Ordering::Acquire));
        assert_eq!(state.phase.load(Ordering::Acquire), 2);
        assert!(state.stopping(Some("aggregator")));
        assert_eq!(state.failed_worker.get().copied(), Some("sampler"));
        assert_eq!(state.exit_code(Ok(())), ERROR_PROCESS_ABORTED.0);
    }

    #[test]
    fn normal_shutdown_does_not_report_worker_loss() {
        let state = Control::default();
        state.stop.store(true, Ordering::Release);
        assert!(state.stopping(Some("storage writer")));
        assert_eq!(state.exit_code(Ok(())), 0);
    }
}
