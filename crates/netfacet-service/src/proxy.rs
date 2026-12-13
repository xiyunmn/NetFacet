//! Endpoint evidence is sampled independently from bytes. UDP bindings do not invent remote flows.
use netfacet_core::aggregate::LocalLeg;
use netfacet_protocol::ProcessKey;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Tcp,
    Udp,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Socket {
    pub address: IpAddr,
    pub port: u16,
}
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub ticks: i64,
    pub pid: u32,
    pub size: u32,
    pub receive: bool,
    pub transport: Transport,
    pub local: Socket,
    pub remote: Socket,
}
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub process: Option<ProcessKey>,
    pub transport: Transport,
    pub local: Socket,
    pub remote: Option<Socket>,
    pub listening: bool,
}
#[derive(Default, Clone)]
pub struct EndpointSnapshot {
    pub at_ms: i64,
    pub endpoints: Vec<Endpoint>,
    pub local_addresses: Vec<IpAddr>,
}
impl EndpointSnapshot {
    fn local(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.local_addresses.contains(&ip)
    }
    fn bound(&self, socket: Socket, destination: Socket) -> bool {
        socket.port == destination.port
            && (socket.address == destination.address
                || (socket.address.is_unspecified()
                    && self.local(destination.address)
                    && socket.address.is_ipv4() == destination.address.is_ipv4()))
    }
    pub(crate) fn local_tcp(&self, packet: &Packet) -> bool {
        packet.transport == Transport::Tcp
            && [packet.local, packet.remote].into_iter().all(|socket| {
                let ip = socket.address.to_canonical();
                socket.port != 0
                    && !ip.is_unspecified()
                    && !matches!(ip, IpAddr::V6(v) if v.is_unicast_link_local())
                    && self.local(ip)
            })
    }
    pub fn classify(
        &self,
        packet: &Packet,
        process: Option<ProcessKey>,
        is_proxy_core: impl Fn(ProcessKey) -> bool,
    ) -> LocalLeg {
        let remote_ip = if packet.transport == Transport::Tcp {
            packet.remote.address.to_canonical()
        } else {
            packet.remote.address
        };
        if !self.local(remote_ip) {
            return LocalLeg::Remote;
        }
        // Kernel records lack an IPv6 zone, so local link-local socket ownership is ambiguous.
        if [packet.local.address, packet.remote.address]
            .into_iter()
            .any(|ip| matches!(ip, IpAddr::V6(v) if v.is_unicast_link_local()))
        {
            return LocalLeg::Unresolved;
        }
        if (crate::unix_packet_ms(packet.ticks) - self.at_ms).abs() > 1500 {
            return LocalLeg::Unresolved;
        }
        let Some(process) = process else {
            return LocalLeg::Unresolved;
        };
        if packet.transport == Transport::Tcp {
            if !self.local_tcp(packet) || packet.pid != process.pid {
                return LocalLeg::Unresolved;
            }
            let exact = |a: Socket, b: Socket| {
                a.port == b.port && a.address.to_canonical() == b.address.to_canonical()
            };
            let unique = |local, remote| {
                let mut rows = self.endpoints.iter().filter(|e| {
                    e.transport == Transport::Tcp
                        && !e.listening
                        && exact(e.local, local)
                        && e.remote.is_some_and(|r| exact(r, remote))
                });
                let owner = rows.next()?.process?;
                rows.next().is_none().then_some(owner)
            };
            let (Some(own), Some(peer)) = (
                unique(packet.local, packet.remote),
                unique(packet.remote, packet.local),
            ) else {
                return LocalLeg::Unresolved;
            };
            if own != process {
                return LocalLeg::Unresolved;
            }
            let (proxy, socket, leg) = match (is_proxy_core(process), is_proxy_core(peer)) {
                (true, false) => (process, packet.local, LocalLeg::ProxyServer),
                (false, true) => (peer, packet.remote, LocalLeg::ConfirmedApplication),
                _ => return LocalLeg::OtherLoopback,
            };
            // The table lacks Connect/Accept direction. Require a proxy listener on
            // the exact bound address and port before treating this as ingress.
            return if self.endpoints.iter().any(|e| {
                e.transport == Transport::Tcp
                    && e.listening
                    && e.process == Some(proxy)
                    && (exact(e.local, socket) || self.bound(e.local, socket))
            }) {
                leg
            } else {
                LocalLeg::Unresolved
            };
        }
        // A proxy core's local server leg is never charged twice. Check its actual bound endpoint.
        if is_proxy_core(process)
            && self
                .endpoints
                .iter()
                .filter(|e| e.transport == Transport::Udp && self.bound(e.local, packet.local))
                .count()
                == 1
            && self.endpoints.iter().any(|e| {
                e.process == Some(process)
                    && e.transport == Transport::Udp
                    && self.bound(e.local, packet.local)
            })
        {
            return LocalLeg::ProxyServer;
        }
        // Ambiguous shared/reused UDP ports have no reliable owner. Bindings are only local evidence.
        let mut matches = self
            .endpoints
            .iter()
            .filter(|e| e.transport == Transport::Udp && self.bound(e.local, packet.remote));
        if let Some(first) = matches.next() {
            if matches.next().is_none()
                && first
                    .process
                    .is_some_and(|owner| owner != process && is_proxy_core(owner))
            {
                return LocalLeg::ConfirmedApplication;
            }
        }
        LocalLeg::Unresolved
    }
}
pub fn v4(raw: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes()))
}
pub fn v6(raw: [u8; 16]) -> IpAddr {
    IpAddr::V6(Ipv6Addr::from(raw))
}

#[cfg(windows)]
pub fn enumerate(
    mut identity: impl FnMut(u32) -> Option<ProcessKey>,
    now: i64,
    local_addresses: Vec<IpAddr>,
) -> windows::core::Result<EndpointSnapshot> {
    use windows::Win32::{Foundation::*, NetworkManagement::IpHelper::*, Networking::WinSock::*};
    let mut snapshot = EndpointSnapshot {
        at_ms: now,
        endpoints: Vec::new(),
        local_addresses,
    };
    for family in [AF_INET, AF_INET6] {
        for tcp in [true, false] {
            let mut needed = 0u32;
            let query = |ptr, size: &mut u32| unsafe {
                if tcp {
                    GetExtendedTcpTable(
                        ptr,
                        size,
                        false,
                        family.0 as u32,
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    )
                } else {
                    GetExtendedUdpTable(ptr, size, false, family.0 as u32, UDP_TABLE_OWNER_PID, 0)
                }
            };
            let first = query(None, &mut needed);
            if first != ERROR_INSUFFICIENT_BUFFER.0 && first != 0 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    first,
                )));
            }
            if needed > 32 * 1024 * 1024 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    ERROR_NOT_ENOUGH_MEMORY.0,
                )));
            }
            let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
            let code = query(Some(buffer.as_mut_ptr().cast()), &mut needed);
            if code != 0 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    code,
                )));
            }
            let count = unsafe { *buffer.as_ptr().cast::<u32>() } as usize;
            macro_rules! table {
                ($table:ty, $row:ty, $convert:expr) => {{
                    let offset = std::mem::offset_of!($table, table);
                    if offset + count * std::mem::size_of::<$row>() > buffer.len() * 8 {
                        return Err(crate::security::denied());
                    }
                    let rows = unsafe {
                        std::slice::from_raw_parts(
                            buffer.as_ptr().cast::<u8>().add(offset).cast::<$row>(),
                            count,
                        )
                    };
                    for row in rows {
                        snapshot
                            .endpoints
                            .push(($convert)(row, identity(row.dwOwningPid)));
                    }
                }};
            }
            if tcp && family == AF_INET {
                table!(
                    MIB_TCPTABLE_OWNER_PID,
                    MIB_TCPROW_OWNER_PID,
                    |r: &MIB_TCPROW_OWNER_PID, process| Endpoint {
                        process,
                        transport: Transport::Tcp,
                        local: Socket {
                            address: v4(r.dwLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: (r.dwState != 2).then_some(Socket {
                            address: v4(r.dwRemoteAddr),
                            port: u16::from_be(r.dwRemotePort as u16)
                        }),
                        listening: r.dwState == 2,
                    }
                );
            } else if tcp {
                table!(
                    MIB_TCP6TABLE_OWNER_PID,
                    MIB_TCP6ROW_OWNER_PID,
                    |r: &MIB_TCP6ROW_OWNER_PID, process| Endpoint {
                        process,
                        transport: Transport::Tcp,
                        local: Socket {
                            address: v6(r.ucLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: (r.dwState != 2).then_some(Socket {
                            address: v6(r.ucRemoteAddr),
                            port: u16::from_be(r.dwRemotePort as u16)
                        }),
                        listening: r.dwState == 2,
                    }
                );
            } else if family == AF_INET {
                table!(
                    MIB_UDPTABLE_OWNER_PID,
                    MIB_UDPROW_OWNER_PID,
                    |r: &MIB_UDPROW_OWNER_PID, process| Endpoint {
                        process,
                        transport: Transport::Udp,
                        local: Socket {
                            address: v4(r.dwLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: None,
                        listening: true,
                    }
                );
            } else {
                table!(
                    MIB_UDP6TABLE_OWNER_PID,
                    MIB_UDP6ROW_OWNER_PID,
                    |r: &MIB_UDP6ROW_OWNER_PID, process| Endpoint {
                        process,
                        transport: Transport::Udp,
                        local: Socket {
                            address: v6(r.ucLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: None,
                        listening: true,
                    }
                );
            }
        }
    }
    Ok(snapshot)
}
