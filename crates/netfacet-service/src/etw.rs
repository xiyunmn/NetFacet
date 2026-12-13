//! Dedicated kernel logger. The callback only validates/decodes fixed records and try-sends.
use crate::{
    proxy::{Packet, Socket, Transport, v4, v6},
    win::*,
};
use std::{
    collections::HashMap,
    mem::{offset_of, size_of},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    thread::JoinHandle,
};
use windows::{
    Win32::{Foundation::*, System::Diagnostics::Etw::*},
    core::{Error, GUID, HRESULT, PWSTR, Result},
};

const TCP: GUID = GUID::from_u128(0x9a280ac0_c8e0_11d1_84e2_00c04fb998a2);
const UDP: GUID = GUID::from_u128(0xbf3a50c5_a9c9_4988_a005_2df0b7c80f80);
const PROCESS: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
const NAME: &str = "NetFacet.KernelNetwork";
pub const QUEUE_CAPACITY: usize = 262_144;

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Traffic(Packet),
    TcpOpened(Packet, bool),
    TcpClosed(Packet),
    Process { pid: u32, ticks: i64, exited: bool },
}
#[derive(Default)]
pub struct Metrics {
    pub events: AtomicU64,
    pub queue_dropped: AtomicU64,
    pub decode_errors: AtomicU64,
    pub depth: AtomicU64,
    pub high_water: AtomicU64,
    pub trace_error: AtomicU64,
}
#[derive(Clone, Copy)]
struct Field {
    offset: usize,
    bytes: usize,
}
struct Layout {
    fields: HashMap<String, Field>,
    min_length: usize,
}
struct Context {
    sender: SyncSender<Event>,
    metrics: Arc<Metrics>,
    layouts: HashMap<(GUID, u8, u8), Option<Layout>>,
}

fn schema(record: &EVENT_RECORD) -> Option<Layout> {
    let mut required = 0;
    let status = unsafe { TdhGetEventInformation(record, None, None, &mut required) };
    if status != ERROR_INSUFFICIENT_BUFFER.0 || required > 1024 * 1024 {
        return None;
    }
    let mut buffer = vec![0u64; (required as usize).div_ceil(8)];
    let status = unsafe {
        TdhGetEventInformation(
            record,
            None,
            Some(buffer.as_mut_ptr().cast()),
            &mut required,
        )
    };
    if status != 0 {
        return None;
    }
    if (required as usize) < size_of::<TRACE_EVENT_INFO>() {
        return None;
    }
    let info = unsafe { &*buffer.as_ptr().cast::<TRACE_EVENT_INFO>() };
    if info.TopLevelPropertyCount > info.PropertyCount
        || info.TopLevelPropertyCount > 128
        || offset_of!(TRACE_EVENT_INFO, EventPropertyInfoArray)
            + info.PropertyCount as usize * size_of::<EVENT_PROPERTY_INFO>()
            > required as usize
    {
        return None;
    }
    let properties = unsafe {
        std::slice::from_raw_parts(
            info.EventPropertyInfoArray.as_ptr(),
            info.TopLevelPropertyCount as usize,
        )
    };
    let mut fields = HashMap::new();
    let mut offset = 0;
    for property in properties {
        // Dynamic arrays, structures and custom schemas cannot define stable offsets.
        if property.Flags.0 & (1 | 2 | 4 | 0x80) != 0
            || property.NameOffset as usize >= required as usize
            || property.NameOffset % 2 != 0
        {
            return None;
        }
        let ptr = unsafe {
            buffer
                .as_ptr()
                .cast::<u8>()
                .add(property.NameOffset as usize)
                .cast::<u16>()
        };
        let max = (required as usize - property.NameOffset as usize) / 2;
        let name_units = unsafe { std::slice::from_raw_parts(ptr, max) };
        let n = name_units.iter().position(|v| *v == 0)?;
        let name = String::from_utf16(&name_units[..n])
            .ok()?
            .to_ascii_lowercase();
        let descriptor = PROPERTY_DATA_DESCRIPTOR {
            PropertyName: ptr as u64,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        };
        let mut length = 0;
        let status = unsafe { TdhGetPropertySize(record, None, &[descriptor], &mut length) };
        if status != 0 {
            return None;
        }
        // String/SID payloads may vary; they are only accepted after all fields needed for PID.
        let typ = unsafe { property.Anonymous1.nonStructType.InType };
        if matches!(typ, 1 | 2 | 19 | 22 | 23) {
            break;
        }
        fields.insert(
            name,
            Field {
                offset,
                bytes: length as usize,
            },
        );
        offset += length as usize;
        let required = if record.EventHeader.ProviderId == PROCESS {
            fields
                .get("processid")
                .or_else(|| fields.get("pid"))
                .is_some_and(|field| field.bytes == 4)
        } else {
            let op = record.EventHeader.EventDescriptor.Opcode;
            let address_bytes = if matches!(op, 26 | 27 | 28 | 29 | 31) {
                16
            } else {
                4
            };
            [
                ("pid", 4),
                ("saddr", address_bytes),
                ("daddr", address_bytes),
                ("sport", 2),
                ("dport", 2),
            ]
            .iter()
            .all(|(name, bytes)| fields.get(*name).is_some_and(|field| field.bytes == *bytes))
                && (!matches!(op, 10 | 11 | 26 | 27)
                    || fields.get("size").is_some_and(|field| field.bytes == 4))
        };
        if required {
            // TDH can reject an opaque trailing connid on real kernel-network records.
            // All fields we consume have been validated; do not parse unrelated tails.
            break;
        }
    }
    Some(Layout {
        fields,
        min_length: offset,
    })
}
impl Layout {
    fn field<'a>(&self, data: &'a [u8], name: &str, bytes: usize) -> Option<&'a [u8]> {
        let field = self.fields.get(name)?;
        if field.bytes != bytes {
            return None;
        }
        data.get(field.offset..field.offset + bytes)
    }
    fn u32(&self, data: &[u8], name: &str) -> Option<u32> {
        Some(u32::from_le_bytes(
            self.field(data, name, 4)?.try_into().ok()?,
        ))
    }
    fn address(&self, data: &[u8], name: &str, ipv6: bool) -> Option<std::net::IpAddr> {
        if ipv6 {
            Some(v6(self.field(data, name, 16)?.try_into().ok()?))
        } else {
            Some(v4(self.u32(data, name)?))
        }
    }
    fn port(&self, data: &[u8], name: &str) -> Option<u16> {
        Some(u16::from_be_bytes(
            self.field(data, name, 2)?.try_into().ok()?,
        ))
    }
    fn decode(&self, record: &EVENT_RECORD) -> Option<Event> {
        if record.UserData.is_null() || record.UserDataLength == 0 {
            return None;
        }
        let data = unsafe {
            std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength as usize)
        };
        if data.len() < self.min_length {
            return None;
        }
        let header = &record.EventHeader;
        let opcode = header.EventDescriptor.Opcode;
        if header.ProviderId == PROCESS {
            let pid = self
                .u32(data, "processid")
                .or_else(|| self.u32(data, "pid"))?;
            return Some(Event::Process {
                pid,
                ticks: header.TimeStamp,
                exited: opcode == 2,
            });
        }
        let ipv6 = matches!(opcode, 26 | 27 | 28 | 29 | 31);
        let source = Socket {
            address: self.address(data, "saddr", ipv6)?,
            port: self.port(data, "sport")?,
        };
        let destination = Socket {
            address: self.address(data, "daddr", ipv6)?,
            port: self.port(data, "dport")?,
        };
        let receive = matches!(opcode, 11 | 27);
        let lifecycle = header.ProviderId == TCP && matches!(opcode, 12 | 13 | 15 | 28 | 29 | 31);
        // TCP receive records use socket-relative endpoints (saddr/sport are local).
        // UDP receive records use the datagram's source and destination.
        let local_is_destination = receive && header.ProviderId == UDP;
        let packet = Packet {
            ticks: header.TimeStamp,
            pid: self.u32(data, "pid")?,
            // Connect/Accept/Disconnect metadata can contain a field called size. It
            // describes the control event and must never reach byte aggregation.
            size: if lifecycle {
                0
            } else {
                self.u32(data, "size")?
            },
            receive,
            transport: if header.ProviderId == TCP {
                Transport::Tcp
            } else {
                Transport::Udp
            },
            local: if local_is_destination {
                destination
            } else {
                source
            },
            remote: if local_is_destination {
                source
            } else {
                destination
            },
        };
        Some(if lifecycle {
            if matches!(opcode, 13 | 29) {
                Event::TcpClosed(packet)
            } else {
                Event::TcpOpened(packet, matches!(opcode, 15 | 31))
            }
        } else {
            Event::Traffic(packet)
        })
    }
}
unsafe extern "system" fn callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let record = unsafe { &*record };
    if record.UserContext.is_null() {
        return;
    }
    let ctx = unsafe { &mut *record.UserContext.cast::<Context>() };
    let header = &record.EventHeader;
    let op = header.EventDescriptor.Opcode;
    let network = header.ProviderId == TCP || header.ProviderId == UDP;
    if !(network && matches!(op, 10 | 11 | 26 | 27)
        || header.ProviderId==TCP && matches!(op,12|13|15|28|29|31)
        // DCStart/DCEnd (3/4) enumerate existing processes, already supplied by the
        // sampler's full handle snapshot; they are not lifecycle transitions.
        || header.ProviderId == PROCESS && matches!(op, 1 | 2))
    {
        return;
    }
    ctx.metrics.events.fetch_add(1, Ordering::Relaxed);
    let key = (header.ProviderId, op, header.EventDescriptor.Version);
    // Known providers/opcodes bound this map to a small fixed set of OS versions.
    if ctx.layouts.len() >= 64 && !ctx.layouts.contains_key(&key) {
        ctx.metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let layout = ctx.layouts.entry(key).or_insert_with(|| schema(record));
    let decoded = layout.as_ref().and_then(|l| l.decode(record));
    let Some(event) = decoded else {
        ctx.metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let depth = ctx.metrics.depth.fetch_add(1, Ordering::Relaxed) + 1;
    match ctx.sender.try_send(event) {
        Ok(()) => {
            ctx.metrics.high_water.fetch_max(depth, Ordering::Relaxed);
        }
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            ctx.metrics.depth.fetch_sub(1, Ordering::Relaxed);
            ctx.metrics.queue_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn properties(logger: &str, guid: GUID) -> Vec<u64> {
    let name = wide(logger);
    let bytes = size_of::<EVENT_TRACE_PROPERTIES>() + name.len() * 2;
    let mut storage = vec![0u64; bytes.div_ceil(8)];
    let p = unsafe { &mut *storage.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
    p.Wnode.BufferSize = (storage.len() * 8) as u32;
    // SYSTEM_LOGGER_MODE enables kernel events for this independent session. The reserved
    // SystemTraceControlGuid is only valid with the shared NT Kernel Logger name.
    p.Wnode.Guid = guid;
    p.Wnode.ClientContext = 2; // System FILETIME clock; no timestamp precision lost in the queue.
    p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    p.BufferSize = 64;
    p.MinimumBuffers = 64;
    p.MaximumBuffers = 256;
    p.FlushTimer = 1;
    p.EnableFlags = EVENT_TRACE_FLAG_NETWORK_TCPIP | EVENT_TRACE_FLAG_PROCESS;
    p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
    p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    unsafe {
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            storage
                .as_mut_ptr()
                .cast::<u8>()
                .add(size_of::<EVENT_TRACE_PROPERTIES>())
                .cast::<u16>(),
            name.len(),
        );
    }
    storage
}
#[derive(Clone, Default)]
pub struct OsMetrics {
    pub events_lost: u64,
    pub realtime_buffers_lost: u64,
    pub log_buffers_lost: u64,
    pub buffers: u32,
    pub free: u32,
}
impl OsMetrics {
    pub fn including(mut self, previous: &Self) -> Self {
        self.events_lost += previous.events_lost;
        self.realtime_buffers_lost += previous.realtime_buffers_lost;
        self.log_buffers_lost += previous.log_buffers_lost;
        self
    }
}
pub struct Session {
    handle: CONTROLTRACE_HANDLE,
    logger: String,
    guid: GUID,
    consumer: Option<JoinHandle<()>>,
    pub metrics: Arc<Metrics>,
    last_raw: [u32; 3],
    pub totals: OsMetrics,
}
impl Session {
    pub fn start(sender: SyncSender<Event>, metrics: Arc<Metrics>) -> Result<Self> {
        Self::start_named(
            NAME,
            GUID::from_u128(0xeaa25d67_215c_4530_868d_b51fe2267099),
            sender,
            metrics,
        )
    }
    fn start_named(
        logger: &str,
        guid: GUID,
        sender: SyncSender<Event>,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        metrics.trace_error.store(0, Ordering::Relaxed);
        let mut properties = properties(logger, guid);
        let name = wide(logger);
        let mut handle = CONTROLTRACE_HANDLE::default();
        unsafe {
            StartTraceW(&mut handle, pcw(&name), properties.as_mut_ptr().cast()).ok()?;
        }
        // Never stop/reuse a pre-existing logger when StartTrace reports ERROR_ALREADY_EXISTS.
        let context = Box::new(Context {
            sender,
            metrics: metrics.clone(),
            layouts: HashMap::new(),
        });
        let pointer = Box::into_raw(context) as usize;
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: PWSTR(name.as_ptr().cast_mut()),
            Context: pointer as *mut _,
            ..Default::default()
        };
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(callback);
        let trace = unsafe { OpenTraceW(&mut logfile) };
        if trace.Value == u64::MAX {
            unsafe {
                drop(Box::from_raw(pointer as *mut Context));
                let _ = ControlTraceW(
                    handle,
                    pcw(&name),
                    properties.as_mut_ptr().cast(),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            return Err(Error::from_thread());
        }
        let m = metrics.clone();
        let consumer = std::thread::spawn(move || {
            let status = unsafe { ProcessTrace(&[trace], None, None) };
            if status != ERROR_SUCCESS && status != ERROR_CANCELLED {
                m.trace_error.store(status.0 as u64, Ordering::Relaxed);
            }
            unsafe {
                let _ = CloseTrace(trace);
                drop(Box::from_raw(pointer as *mut Context));
            }
        });
        Ok(Self {
            handle,
            logger: logger.to_owned(),
            guid,
            consumer: Some(consumer),
            metrics,
            last_raw: [0; 3],
            totals: OsMetrics::default(),
        })
    }
    pub fn poll(&mut self) -> Result<OsMetrics> {
        let mut props = properties(&self.logger, self.guid);
        let name = wide(&self.logger);
        unsafe {
            ControlTraceW(
                self.handle,
                pcw(&name),
                props.as_mut_ptr().cast(),
                EVENT_TRACE_CONTROL_QUERY,
            )
            .ok()?;
        }
        let p = unsafe { &*props.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        let raw = [p.EventsLost, p.RealTimeBuffersLost, p.LogBuffersLost];
        let delta = std::array::from_fn::<_, 3, _>(|i| {
            if raw[i] >= self.last_raw[i] {
                (raw[i] - self.last_raw[i]) as u64
            } else {
                raw[i] as u64
            }
        });
        self.last_raw = raw;
        self.totals.events_lost += delta[0];
        self.totals.realtime_buffers_lost += delta[1];
        self.totals.log_buffers_lost += delta[2];
        self.totals.buffers = p.NumberOfBuffers;
        self.totals.free = p.FreeBuffers;
        let code = self.metrics.trace_error.load(Ordering::Relaxed);
        if code != 0 {
            return Err(Error::from_hresult(crate::win::hresult(code as u32)));
        }
        Ok(self.totals.clone())
    }
    pub fn stop(&mut self) -> Result<()> {
        if self.consumer.is_none() {
            return Ok(());
        }
        let mut props = properties(&self.logger, self.guid);
        let name = wide(&self.logger);
        unsafe {
            ControlTraceW(
                self.handle,
                pcw(&name),
                props.as_mut_ptr().cast(),
                EVENT_TRACE_CONTROL_STOP,
            )
            .ok()?;
        }
        if self.consumer.take().expect("consumer").join().is_err() {
            return Err(Error::from_hresult(HRESULT(0x80004005u32 as i32)));
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Err(e) = self.stop() {
            eprintln!("ETW stop failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    #[ignore = "requires permission to start an independent Windows kernel ETW session"]
    fn live_short_loopback_flows() {
        use crate::{
            connections::{self, EndpointOwner, local_tcp::LocalTcp},
            security::process_times,
        };
        use netfacet_core::{
            aggregate::{Aggregator, LocalLeg, TrafficEvent},
            identity::ProcessIdentity,
            rules::RuleSet,
        };
        use netfacet_protocol::{
            AppIdentity, AppKind, Bytes, ConnectionState, ProcessKey, RuleDraft, RuleFlags,
            RuleMatch, Scope,
        };
        use std::{
            io::{Read, Write},
            net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
            os::windows::io::AsRawHandle,
            process::Command,
            time::{Duration, Instant},
        };

        const CHILD: &str = "NETFACET_ETW_TEST_PEER";
        if let Ok(peer) = std::env::var(CHILD) {
            let peer: SocketAddr = peer.parse().unwrap();
            let mut tcp = TcpStream::connect(peer).unwrap();
            tcp.write_all(&[1; 413]).unwrap();
            tcp.read_exact(&mut [0; 829]).unwrap();
            drop(tcp);
            let udp = UdpSocket::bind(SocketAddr::new(peer.ip(), 0)).unwrap();
            udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            udp.send_to(&[2; 317], peer).unwrap();
            assert_eq!(udp.recv_from(&mut [0; 1024]).unwrap().0, 631);
            std::thread::sleep(Duration::from_millis(20));
            return;
        }

        let pid = std::process::id();
        let current = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        let server_start = process_times(current).unwrap().0;
        let server_key = ProcessKey {
            pid,
            start_time_utc: server_start,
        };
        let logger = format!("NetFacet.ShortLoopback.{pid}");
        let (tx, rx) = mpsc::sync_channel(QUEUE_CAPACITY);
        let metrics = Arc::new(Metrics::default());
        let mut session = Session::start_named(
            &logger,
            GUID::from_u128(0x48fc36b9_ef32_4949_b3bd_053400000000 | u128::from(pid)),
            tx,
            metrics.clone(),
        )
        .expect("start uniquely named kernel logger");
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let listener = TcpListener::bind(address).unwrap();
            let peer = listener.local_addr().unwrap();
            let udp = UdpSocket::bind(peer).unwrap();
            udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let owner = |p| EndpointOwner {
                process: (p == pid).then_some(server_key),
                ..Default::default()
            };
            let before = connections::enumerate(owner, now_ms()).unwrap();
            assert!(before.rows.iter().any(|row| row.pid == pid
                && row.local.port == peer.port()
                && row.state == ConnectionState::Listen));
            let start = Instant::now();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "etw::tests::live_short_loopback_flows",
                ])
                .env(CHILD, peer.to_string())
                .spawn()
                .unwrap();
            let (mut tcp, client) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            tcp.read_exact(&mut [0; 413]).unwrap();
            tcp.write_all(&[2; 829]).unwrap();
            assert_eq!(tcp.read(&mut [0; 1]).unwrap(), 0);
            drop(tcp);
            let tcp_elapsed = start.elapsed();
            let after = connections::enumerate(owner, now_ms()).unwrap();
            assert!(before.rows.iter().chain(&after.rows).all(|row| {
                !([peer.port(), client.port()].contains(&row.local.port)
                    && row
                        .remote
                        .is_some_and(|r| [peer.port(), client.port()].contains(&r.port))
                    && row.state == ConnectionState::Established)
            }));
            let (len, udp_peer) = udp.recv_from(&mut [0; 1024]).unwrap();
            assert_eq!(len, 317);
            udp.send_to(&[1; 631], udp_peer).unwrap();
            assert!(child.wait().unwrap().success());
            let (client_start, client_end) = process_times(HANDLE(child.as_raw_handle())).unwrap();
            let client_key = ProcessKey {
                pid: child.id(),
                start_time_utc: client_start,
            };
            let identities = |p, t| {
                if p == pid && t >= server_start {
                    Some(server_key)
                } else if p == child.id()
                    && t >= client_start
                    && client_end.is_none_or(|end| t < end)
                {
                    Some(client_key)
                } else {
                    None
                }
            };
            let deadline = Instant::now() + Duration::from_millis(2200);
            let mut events = Vec::new();
            while let Ok(event) =
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                let packet = match event {
                    Event::Traffic(p) | Event::TcpOpened(p, _) | Event::TcpClosed(p) => p,
                    Event::Process { .. } => continue,
                };
                if [pid, child.id()].contains(&packet.pid)
                    && [packet.local.port, packet.remote.port].contains(&peer.port())
                {
                    events.push(event);
                }
            }
            assert!(tcp_elapsed < Duration::from_secs(1));
            let mut evidence = LocalTcp::default();
            let mut counts = [0; 4];
            let snapshot = before.proxy_snapshot(vec![]);
            for event in &events {
                match *event {
                    Event::TcpOpened(p, accepted) => {
                        assert_eq!(p.size, 0);
                        counts[usize::from(accepted)] += 1;
                        evidence.record(&p, Some(accepted), &snapshot);
                    }
                    Event::TcpClosed(p) => {
                        assert_eq!(p.size, 0);
                        counts[2 + usize::from(p.pid == pid)] += 1;
                        evidence.record(&p, None, &snapshot);
                    }
                    Event::Traffic(p) if p.transport == Transport::Tcp => {
                        assert!(evidence.defer(p))
                    }
                    _ => {}
                }
            }
            assert_eq!(counts, [1, 1, 1, 1]);
            let mut rules = RuleSet::new([(1, "probe-app.exe"), (2, "probe-proxy.exe")].map(
                |(id, exe)| AppIdentity {
                    id,
                    display_name: exe.into(),
                    exe_path: Some(format!(r"C:\Test\{exe}")),
                    msix_key: None,
                    kind: AppKind::Desktop,
                },
            ));
            rules
                .upsert(
                    None,
                    RuleDraft {
                        matcher: RuleMatch::Exe("probe-proxy.exe".into()),
                        flags: RuleFlags {
                            is_proxy_core: true,
                            ..Default::default()
                        },
                    },
                    0,
                    0,
                )
                .unwrap();
            let mut aggregate = Aggregator::default();
            for (key, id, end) in [(client_key, 1, client_end), (server_key, 2, None)] {
                aggregate.processes.insert(ProcessIdentity {
                    key,
                    app_id: Some(id),
                    start_ms: unix_ms(key.start_time_utc),
                    end_ms: end.map(unix_ms),
                });
            }
            let zone = crate::timezone::Zone::current().unwrap();
            let hours = zone.hours(now_ms()).unwrap();
            let mut udp_records = 0;
            let mut tcp_records = 0;
            let mut add = |p: Packet, local_leg| {
                let at = unix_ms(p.ticks);
                let bytes = if p.receive {
                    Bytes {
                        rx: p.size.into(),
                        tx: 0,
                    }
                } else {
                    Bytes {
                        rx: 0,
                        tx: p.size.into(),
                    }
                };
                aggregate.traffic(
                    &TrafficEvent {
                        ts_ms: at,
                        process: identities(p.pid, p.ticks),
                        adapter_id: None,
                        profile_id: None,
                        bytes,
                        local_leg,
                        on_link: false,
                        host: None,
                    },
                    hours.iter().find(|h| h.contains(at)).unwrap(),
                    &rules,
                );
            };
            for event in events {
                if let Event::Traffic(p) = event {
                    if p.transport == Transport::Udp {
                        let expected = if p.receive == (p.pid == pid) {
                            317
                        } else {
                            631
                        };
                        assert_eq!(p.size, expected);
                        let (local, remote) = if p.pid == pid {
                            (peer, udp_peer)
                        } else {
                            (udp_peer, peer)
                        };
                        assert_eq!((p.local.address, p.local.port), (local.ip(), local.port()));
                        assert_eq!(
                            (p.remote.address, p.remote.port),
                            (remote.ip(), remote.port())
                        );
                        assert_eq!(
                            snapshot.classify(&p, identities(p.pid, p.ticks), |k| k == server_key),
                            if p.pid == pid {
                                LocalLeg::ProxyServer
                            } else {
                                LocalLeg::ConfirmedApplication
                            }
                        );
                        udp_records += 1;
                    }
                }
            }
            while let Some(p) = evidence.ready(now_ms(), true) {
                if p.size == 0 {
                    continue;
                }
                let (local, remote) = if p.pid == pid {
                    (peer, client)
                } else {
                    (client, peer)
                };
                assert_eq!((p.local.address, p.local.port), (local.ip(), local.port()));
                assert_eq!(
                    (p.remote.address, p.remote.port),
                    (remote.ip(), remote.port())
                );
                assert_eq!(
                    snapshot.classify(&p, identities(p.pid, p.ticks), |k| k == server_key),
                    LocalLeg::Unresolved
                );
                let leg =
                    evidence.classify(&p, &snapshot, identities(p.pid, p.ticks), identities, |k| {
                        Some(k == server_key)
                    });
                assert_eq!(
                    leg,
                    if p.pid == pid {
                        LocalLeg::ProxyServer
                    } else {
                        LocalLeg::ConfirmedApplication
                    }
                );
                add(p, leg);
                tcp_records += 1;
            }
            assert_eq!((tcp_records, udp_records), (4, 4));
            // A proxy's distinct egress is counted only in its raw scope and as unmapped.
            add(
                Packet {
                    ticks: (now_ms() + 11_644_473_600_000) * 10_000,
                    pid,
                    size: 149,
                    receive: false,
                    transport: Transport::Tcp,
                    local: Socket {
                        address: peer.ip(),
                        port: peer.port(),
                    },
                    remote: Socket {
                        address: "192.0.2.1".parse().unwrap(),
                        port: 443,
                    },
                },
                LocalLeg::Remote,
            );
            let sum = |scope| {
                aggregate.usage().filter(|r| r.key.scope == scope).fold(
                    Bytes::default(),
                    |sum, r| Bytes {
                        rx: sum.rx + r.bytes.rx,
                        tx: sum.tx + r.bytes.tx,
                    },
                )
            };
            assert_eq!(sum(Scope::App), Bytes { rx: 829, tx: 413 });
            assert_eq!(sum(Scope::Proxy), Bytes { rx: 0, tx: 149 });
            assert_eq!(sum(Scope::Unattributed), Bytes { rx: 0, tx: 149 });
            eprintln!(
                "{}: TCP closed in {tcp_elapsed:?}, 413 B sent / 829 B received; UDP 317 B sent / 631 B received",
                peer.ip()
            );
        }
        let os = session.poll().unwrap();
        assert_eq!(
            (
                os.events_lost,
                os.realtime_buffers_lost,
                os.log_buffers_lost
            ),
            (0, 0, 0)
        );
        assert_eq!(metrics.queue_dropped.load(Ordering::Relaxed), 0);
        session.stop().unwrap();
    }
    #[test]
    fn initial_process_rundown_does_not_flood_lifecycle_refresh() {
        let (sender, rx) = mpsc::sync_channel(1);
        let metrics = Arc::new(Metrics::default());
        let mut context = Context {
            sender,
            metrics: metrics.clone(),
            layouts: HashMap::new(),
        };
        let mut record = EVENT_RECORD::default();
        record.EventHeader.ProviderId = PROCESS;
        record.UserContext = (&mut context as *mut Context).cast();
        for opcode in [3, 4] {
            record.EventHeader.EventDescriptor.Opcode = opcode;
            unsafe {
                callback(&mut record);
            }
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(metrics.events.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.decode_errors.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.queue_dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn actual_tdh_network_v2_schema_stops_after_required_prefix() {
        // Real kernel-network receive records on this Windows version have an opaque
        // trailing connid that TDH can reject. No fabricated Layout is injected here.
        for (provider, opcode) in [(TCP, 11), (TCP, 27), (UDP, 11), (UDP, 27)] {
            let (local, remote): (std::net::IpAddr, std::net::IpAddr) = if opcode == 11 {
                ("192.0.2.10".parse().unwrap(), "192.0.2.20".parse().unwrap())
            } else {
                (
                    "2001:db8::10".parse().unwrap(),
                    "2001:db8::20".parse().unwrap(),
                )
            };
            let (source, destination) = if provider == TCP {
                (
                    Socket {
                        address: local,
                        port: 50000,
                    },
                    Socket {
                        address: remote,
                        port: 443,
                    },
                )
            } else {
                (
                    Socket {
                        address: remote,
                        port: 443,
                    },
                    Socket {
                        address: local,
                        port: 50000,
                    },
                )
            };
            let width = if opcode == 11 { 4 } else { 16 };
            let mut payload = vec![0u8; 20 + width * 2];
            payload[..4].copy_from_slice(&1234u32.to_le_bytes());
            payload[4..8].copy_from_slice(&512u32.to_le_bytes());
            for (addr_offset, port_offset, endpoint) in [
                (8, 8 + 2 * width, destination),
                (8 + width, 10 + 2 * width, source),
            ] {
                let address = &mut payload[addr_offset..addr_offset + width];
                match endpoint.address {
                    std::net::IpAddr::V4(ip) => address.copy_from_slice(&ip.octets()),
                    std::net::IpAddr::V6(ip) => address.copy_from_slice(&ip.octets()),
                }
                payload[port_offset..port_offset + 2].copy_from_slice(&endpoint.port.to_be_bytes());
            }
            let mut record = EVENT_RECORD::default();
            record.EventHeader.Size = size_of::<EVENT_HEADER>() as u16;
            record.EventHeader.Flags =
                (EVENT_HEADER_FLAG_CLASSIC_HEADER | EVENT_HEADER_FLAG_64_BIT_HEADER) as u16;
            record.EventHeader.ProviderId = provider;
            record.EventHeader.EventDescriptor.Opcode = opcode;
            record.EventHeader.EventDescriptor.Version = 2;
            record.UserData = payload.as_mut_ptr().cast();
            record.UserDataLength = payload.len() as u16;
            let layout = schema(&record).expect("installed TDH network schema");
            assert_eq!(layout.min_length, 12 + 2 * width);
            assert!(!layout.fields.contains_key("connid"));
            let Some(Event::Traffic(packet)) = layout.decode(&record) else {
                panic!("required network prefix should decode");
            };
            assert_eq!(packet.pid, 1234);
            assert_eq!(packet.size, 512);
            assert!(packet.receive);
            assert_eq!(
                packet.local,
                Socket {
                    address: local,
                    port: 50000
                }
            );
            assert_eq!(
                packet.remote,
                Socket {
                    address: remote,
                    port: 443
                }
            );
        }
    }

    #[test]
    fn installed_tdh_tcp_lifecycle_schemas_decode_without_charging_control_size() {
        for opcode in [12, 13, 15, 28, 29, 31] {
            let mut payload = [0u8; 128];
            payload[..4].copy_from_slice(&1234u32.to_le_bytes());
            payload[4..8].copy_from_slice(&65535u32.to_le_bytes());
            let mut record = EVENT_RECORD::default();
            record.EventHeader.Size = size_of::<EVENT_HEADER>() as u16;
            record.EventHeader.Flags =
                (EVENT_HEADER_FLAG_CLASSIC_HEADER | EVENT_HEADER_FLAG_64_BIT_HEADER) as u16;
            record.EventHeader.ProviderId = TCP;
            record.EventHeader.EventDescriptor.Opcode = opcode;
            record.EventHeader.EventDescriptor.Version = 2;
            record.UserData = payload.as_mut_ptr().cast();
            record.UserDataLength = payload.len() as u16;
            let layout = schema(&record).expect("installed lifecycle TDH schema");
            assert_eq!(layout.min_length, if opcode >= 26 { 44 } else { 20 });
            let decoded = layout.decode(&record).expect("validated lifecycle prefix");
            let packet = match decoded {
                Event::TcpOpened(p, accepted) => {
                    assert!(matches!(opcode, 12 | 15 | 28 | 31));
                    assert_eq!(accepted, matches!(opcode, 15 | 31));
                    p
                }
                Event::TcpClosed(p) => {
                    assert!(matches!(opcode, 13 | 29));
                    p
                }
                _ => panic!("TCP control events must never enter the traffic path"),
            };
            assert_eq!(packet.pid, 1234);
            assert_eq!(packet.size, 0);
        }
    }

    fn layout(ipv6: bool) -> Layout {
        let mut fields = HashMap::new();
        let width = if ipv6 { 16 } else { 4 };
        for (name, offset, bytes) in [
            ("pid", 0, 4),
            ("size", 4, 4),
            ("daddr", 8, width),
            ("saddr", 8 + width, width),
            ("dport", 8 + width * 2, 2),
            ("sport", 10 + width * 2, 2),
        ] {
            fields.insert(name.into(), Field { offset, bytes });
        }
        Layout {
            fields,
            min_length: 12 + width * 2,
        }
    }
    #[test]
    fn ipv4_payload_pid_direction_and_retransmit_exclusion() {
        let (sender, rx) = mpsc::sync_channel(1);
        let metrics = Arc::new(Metrics::default());
        let mut ctx = Context {
            sender,
            metrics: metrics.clone(),
            layouts: HashMap::new(),
        };
        ctx.layouts.insert((TCP, 11, 2), Some(layout(false)));
        let mut data = vec![0u8; 20];
        data[..4].copy_from_slice(&10u32.to_le_bytes());
        data[4..8].copy_from_slice(&123u32.to_le_bytes());
        data[8..12].copy_from_slice(&[8, 8, 8, 8]);
        data[12..16].copy_from_slice(&[127, 0, 0, 1]);
        data[16..18].copy_from_slice(&443u16.to_be_bytes());
        data[18..20].copy_from_slice(&50000u16.to_be_bytes());
        let mut record = EVENT_RECORD::default();
        record.EventHeader.ProviderId = TCP;
        record.EventHeader.ProcessId = 99;
        record.EventHeader.EventDescriptor.Opcode = 11;
        record.EventHeader.EventDescriptor.Version = 2;
        record.UserData = data.as_mut_ptr().cast();
        record.UserDataLength = data.len() as u16;
        record.UserContext = (&mut ctx as *mut Context).cast();
        unsafe {
            callback(&mut record);
        }
        let Event::Traffic(packet) = rx.try_recv().unwrap() else {
            panic!("traffic expected")
        };
        assert_eq!(packet.pid, 10);
        assert_eq!(
            packet.local.address,
            "127.0.0.1".parse::<std::net::IpAddr>().unwrap()
        );
        assert_eq!(packet.local.port, 50000);
        assert_eq!(packet.remote.port, 443);
        assert!(packet.receive);
        record.EventHeader.EventDescriptor.Opcode = 14;
        unsafe {
            callback(&mut record);
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(metrics.events.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn ipv6_decode_and_full_queue_loss_are_explicit() {
        let (sender, rx) = mpsc::sync_channel(1);
        let metrics = Arc::new(Metrics::default());
        let mut ctx = Context {
            sender,
            metrics: metrics.clone(),
            layouts: HashMap::new(),
        };
        ctx.layouts.insert((UDP, 26, 2), Some(layout(true)));
        let mut data = vec![0u8; 44];
        data[..4].copy_from_slice(&42u32.to_le_bytes());
        data[4..8].copy_from_slice(&88u32.to_le_bytes());
        data[8..24].copy_from_slice(
            &"2001:db8::2"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
                .octets(),
        );
        data[24..40].copy_from_slice(
            &"2001:db8::1"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
                .octets(),
        );
        data[40..42].copy_from_slice(&53u16.to_be_bytes());
        data[42..44].copy_from_slice(&50000u16.to_be_bytes());
        let mut record = EVENT_RECORD::default();
        record.EventHeader.ProviderId = UDP;
        record.EventHeader.EventDescriptor.Opcode = 26;
        record.EventHeader.EventDescriptor.Version = 2;
        record.UserData = data.as_mut_ptr().cast();
        record.UserDataLength = 44;
        record.UserContext = (&mut ctx as *mut Context).cast();
        unsafe {
            callback(&mut record);
            callback(&mut record);
        }
        assert_eq!(metrics.queue_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.depth.load(Ordering::Relaxed), 1);
        let Event::Traffic(packet) = rx.try_recv().unwrap() else {
            panic!("traffic expected")
        };
        assert_eq!(packet.remote.port, 53);
        assert_eq!(packet.local.port, 50000);
        assert!(!packet.receive);
        assert_eq!(packet.size, 88);
        record.UserDataLength = 0;
        unsafe {
            callback(&mut record);
        }
        assert_eq!(metrics.decode_errors.load(Ordering::Relaxed), 1);
    }
}
