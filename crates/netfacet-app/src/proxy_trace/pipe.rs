use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::Instant,
};

use netfacet_protocol::ProcessKey;
use windows::{
    Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
            ERROR_PIPE_NOT_CONNECTED, ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE,
            WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING, ReadFile,
            SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED},
            Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW},
            Threading::{CreateEventW, ResetEvent},
        },
    },
    core::PCWSTR,
};

use super::{
    CANCEL_POLL, ControllerSnapshot, TraceCancellation, TraceStatus, TraceUnavailable,
    check_deadline, http, http_response, owner,
};

const CONNECTION_FAILED: TraceStatus = TraceStatus::Unavailable(TraceUnavailable::ConnectionFailed);

pub(super) fn get_connections(
    path: &str,
    secret: Option<&str>,
    process: Option<ProcessKey>,
    cancel: &TraceCancellation,
    deadline: Instant,
) -> Result<ControllerSnapshot, TraceStatus> {
    let mut pipe = Pipe::open(path, cancel, deadline)?;
    if process.is_some_and(|process| !pipe.owner_matches(process)) {
        return Err(TraceStatus::NoMatch);
    }
    let request = http::connections_request("localhost", secret);
    pipe.write_all(request.as_bytes())?;
    let (body, at_ms) = http_response::read(|buffer| pipe.read(buffer))?;
    Ok(ControllerSnapshot {
        body,
        at_ms,
        owner_matches: process.is_some(),
    })
}

struct Pipe<'a> {
    handle: OwnedHandle,
    ready: OwnedHandle,
    cancel: &'a TraceCancellation,
    deadline: Instant,
}

impl<'a> Pipe<'a> {
    fn open(
        path: &str,
        cancel: &'a TraceCancellation,
        deadline: Instant,
    ) -> Result<Self, TraceStatus> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let path = PCWSTR(wide.as_ptr());
        let handle = loop {
            check_deadline(cancel, deadline)?;
            let result = unsafe {
                CreateFileW(
                    path,
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            match result {
                Ok(handle) => break unsafe { OwnedHandle::from_raw_handle(handle.0) },
                Err(error) if error.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    // A server instance may be occupied. Wait only one cancellation interval.
                    match unsafe { WaitNamedPipeW(path, wait_ms(deadline)) }.ok() {
                        Ok(()) => (),
                        Err(error) if error.code() == ERROR_SEM_TIMEOUT.to_hresult() => (),
                        Err(_) => return Err(CONNECTION_FAILED),
                    }
                }
                Err(_) => return Err(CONNECTION_FAILED),
            }
        };
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|_| CONNECTION_FAILED)?;
        let ready = unsafe { OwnedHandle::from_raw_handle(event.0) };
        Ok(Self {
            handle,
            ready,
            cancel,
            deadline,
        })
    }

    fn owner_matches(&self, expected: ProcessKey) -> bool {
        let mut pid = 0;
        let handle = HANDLE(self.handle.as_raw_handle());
        unsafe { GetNamedPipeServerProcessId(handle, &mut pid) }.is_ok()
            && owner::matches_process(pid, expected)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, TraceStatus> {
        let handle = HANDLE(self.handle.as_raw_handle());
        self.transfer(true, |overlapped| unsafe {
            ReadFile(handle, Some(buffer), None, Some(overlapped))
        })
    }

    fn write_all(&mut self, mut data: &[u8]) -> Result<(), TraceStatus> {
        let handle = HANDLE(self.handle.as_raw_handle());
        while !data.is_empty() {
            let count = self.transfer(false, |overlapped| unsafe {
                WriteFile(handle, Some(data), None, Some(overlapped))
            })?;
            if count == 0 {
                return Err(CONNECTION_FAILED);
            }
            data = data.get(count..).ok_or(CONNECTION_FAILED)?;
        }
        Ok(())
    }

    fn transfer(
        &mut self,
        is_read: bool,
        start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<usize, TraceStatus> {
        check_deadline(self.cancel, self.deadline)?;
        let handle = HANDLE(self.handle.as_raw_handle());
        let event = HANDLE(self.ready.as_raw_handle());
        unsafe { ResetEvent(event) }.map_err(|_| CONNECTION_FAILED)?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let raw = &raw mut overlapped;
        let mut count = 0;
        let result = match start(raw) {
            Ok(()) => unsafe { GetOverlappedResult(handle, raw, &mut count, false) },
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                let mut pending = PendingIo {
                    handle,
                    overlapped: raw,
                };
                loop {
                    check_deadline(self.cancel, self.deadline)?;
                    let result = unsafe {
                        GetOverlappedResultEx(
                            handle,
                            raw,
                            &mut count,
                            wait_ms(self.deadline),
                            false,
                        )
                    };
                    match result {
                        Err(error)
                            if error.code()
                                == windows::core::WIN32_ERROR(WAIT_TIMEOUT.0).to_hresult() =>
                        {
                            ()
                        }
                        Ok(()) => {
                            pending.overlapped = std::ptr::null_mut();
                            break Ok(());
                        }
                        Err(error) => break Err(error),
                    }
                }
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => Ok(count as usize),
            Err(error) if is_read && is_disconnected(error.code()) => Ok(0),
            Err(_) => Err(CONNECTION_FAILED),
        }
    }
}

struct PendingIo {
    handle: HANDLE,
    overlapped: *mut OVERLAPPED,
}

impl Drop for PendingIo {
    fn drop(&mut self) {
        if !self.overlapped.is_null() {
            let mut discarded = 0;
            // Cancellation can race with ordinary completion. Always harvest before
            // the caller can free the data slice, OVERLAPPED, event, or pipe handle.
            unsafe {
                let _ = CancelIoEx(self.handle, Some(self.overlapped));
                let _ = GetOverlappedResult(self.handle, self.overlapped, &mut discarded, true);
            }
        }
    }
}

fn wait_ms(deadline: Instant) -> u32 {
    deadline
        .saturating_duration_since(Instant::now())
        .min(CANCEL_POLL)
        .as_millis()
        .max(1) as u32
}

fn is_disconnected(code: windows::core::HRESULT) -> bool {
    [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED]
        .into_iter()
        .any(|error| error.to_hresult() == code)
}
