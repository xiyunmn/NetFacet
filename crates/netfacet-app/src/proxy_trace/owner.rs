use std::{
    mem::{offset_of, size_of},
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};

use netfacet_protocol::ProcessKey;
use windows::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
        MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::{ADDRESS_FAMILY, AF_INET, AF_INET6},
    System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

const MAX_TCP_TABLE_BYTES: u32 = 8 * 1024 * 1024;

pub(super) fn matches_process(pid: u32, expected: ProcessKey) -> bool {
    if pid == 0 || pid != expected.pid || expected.start_time_utc <= 0 {
        return false;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    matches!(
        crate::pipe_client::win_pipe::process_times(HANDLE(handle.as_raw_handle())),
        Ok((start, None)) if start == expected.start_time_utc
    )
}

/// Look up the server side of this request's actual connected socket.
pub(super) fn tcp_pid(client: SocketAddr, server: SocketAddr) -> Option<u32> {
    match (client, server) {
        (SocketAddr::V4(client), SocketAddr::V4(server)) => {
            // The table class and family below specify rows of this exact type.
            unsafe {
                find_tcp_pid(
                    AF_INET,
                    offset_of!(MIB_TCPTABLE_OWNER_PID, table),
                    |row: &MIB_TCPROW_OWNER_PID| {
                        (row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
                            && Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()) == *server.ip()
                            && u16::from_be(row.dwLocalPort as u16) == server.port()
                            && Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()) == *client.ip()
                            && u16::from_be(row.dwRemotePort as u16) == client.port())
                        .then_some(row.dwOwningPid)
                    },
                )
            }
        }
        (SocketAddr::V6(client), SocketAddr::V6(server)) => {
            // The table class and family below specify rows of this exact type.
            unsafe {
                find_tcp_pid(
                    AF_INET6,
                    offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
                    |row: &MIB_TCP6ROW_OWNER_PID| {
                        (row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
                            && row.ucLocalAddr == server.ip().octets()
                            && u32::from_be(row.dwLocalScopeId) == server.scope_id()
                            && u16::from_be(row.dwLocalPort as u16) == server.port()
                            && row.ucRemoteAddr == client.ip().octets()
                            && u32::from_be(row.dwRemoteScopeId) == client.scope_id()
                            && u16::from_be(row.dwRemotePort as u16) == client.port())
                        .then_some(row.dwOwningPid)
                    },
                )
            }
        }
        _ => None,
    }
}

/// `T` must match the Windows row type for `family` and `offset` must be its table offset.
unsafe fn find_tcp_pid<T>(
    family: ADDRESS_FAMILY,
    offset: usize,
    matches: impl Fn(&T) -> Option<u32>,
) -> Option<u32> {
    let mut bytes = 0;
    let query = |output, bytes: &mut u32| unsafe {
        GetExtendedTcpTable(
            output,
            bytes,
            false,
            u32::from(family.0),
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        )
    };
    if query(None, &mut bytes) != ERROR_INSUFFICIENT_BUFFER.0 || bytes > MAX_TCP_TABLE_BYTES {
        return None;
    }
    let mut buffer = vec![0u32; (bytes as usize).div_ceil(size_of::<u32>())];
    let capacity = buffer.len() * size_of::<u32>();
    if capacity < offset || query(Some(buffer.as_mut_ptr().cast()), &mut bytes) != 0 {
        return None;
    }
    let count = *buffer.first()? as usize;
    let used = offset.checked_add(count.checked_mul(size_of::<T>())?)?;
    if used > capacity || used > bytes as usize {
        return None;
    }
    // The table layout, alignment and numeric fields come from the Windows bindings.
    let rows = unsafe {
        std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>().add(offset).cast::<T>(), count)
    };
    let mut matching = rows.iter().filter_map(matches);
    let pid = matching.next()?;
    (pid != 0 && matching.next().is_none()).then_some(pid)
}
