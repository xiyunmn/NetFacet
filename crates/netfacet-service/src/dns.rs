//! Bounded name evidence. TTL-less DNS Client events are never assigned invented TTLs.
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

use netfacet_protocol::{Id, NameEvidence, ProcessKey};
use windows::{
    Win32::{Foundation::*, System::Diagnostics::Etw::*},
    core::{GUID, Result},
};

const DNS_CLIENT: GUID = GUID::from_u128(0x1c95126e_7eea_49a9_a3fe_a378b03ddb4d);
const CACHE_LIMIT: usize = 4096;

#[derive(Debug, Clone)]
pub struct DnsSchemaReport {
    pub checked_events: u32,
    pub has_process_answers: bool,
    pub has_ttl: bool,
    pub detail: String,
}

/// Read registered TDH manifest metadata without enabling an ETW session or emitting DNS.
/// Current Windows DNS Client QueryResults templates have ClientPID but no TTL; a
/// pointer-valued QueryBlob is not usable answer evidence in this process.
pub fn probe_dns_client() -> Result<DnsSchemaReport> {
    let mut needed = 0;
    let first = unsafe { TdhEnumerateManifestProviderEvents(&DNS_CLIENT, None, &mut needed) };
    if first != ERROR_INSUFFICIENT_BUFFER.0 {
        return Err(windows::core::Error::from_hresult(crate::win::hresult(
            first.max(1),
        )));
    }
    if (needed as usize) < std::mem::size_of::<PROVIDER_EVENT_INFO>() || needed > 4 * 1024 * 1024 {
        return Err(crate::security::denied());
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    unsafe {
        WIN32_ERROR(TdhEnumerateManifestProviderEvents(
            &DNS_CLIENT,
            Some(buffer.as_mut_ptr().cast()),
            &mut needed,
        ))
        .ok()?;
    }
    let info = unsafe { &*buffer.as_ptr().cast::<PROVIDER_EVENT_INFO>() };
    let count = info.NumberOfEvents as usize;
    if count > 4096
        || std::mem::offset_of!(PROVIDER_EVENT_INFO, EventDescriptorsArray)
            + count * std::mem::size_of::<EVENT_DESCRIPTOR>()
            > needed as usize
    {
        return Err(crate::security::denied());
    }
    let events = unsafe { std::slice::from_raw_parts(info.EventDescriptorsArray.as_ptr(), count) };
    let mut answers = false;
    let mut ttl = false;
    for event in events {
        let mut size = 0;
        let first = unsafe { TdhGetManifestEventInformation(&DNS_CLIENT, event, None, &mut size) };
        if first != ERROR_INSUFFICIENT_BUFFER.0
            || size > 1024 * 1024
            || (size as usize) < std::mem::size_of::<TRACE_EVENT_INFO>()
        {
            continue;
        }
        let mut metadata = vec![0u64; (size as usize).div_ceil(8)];
        if unsafe {
            TdhGetManifestEventInformation(
                &DNS_CLIENT,
                event,
                Some(metadata.as_mut_ptr().cast()),
                &mut size,
            )
        } != 0
        {
            continue;
        }
        let info = unsafe { &*metadata.as_ptr().cast::<TRACE_EVENT_INFO>() };
        if info.TopLevelPropertyCount > 128
            || info.TopLevelPropertyCount > info.PropertyCount
            || std::mem::offset_of!(TRACE_EVENT_INFO, EventPropertyInfoArray)
                + info.PropertyCount as usize * std::mem::size_of::<EVENT_PROPERTY_INFO>()
                > size as usize
        {
            continue;
        }
        let properties = unsafe {
            std::slice::from_raw_parts(
                info.EventPropertyInfoArray.as_ptr(),
                info.TopLevelPropertyCount as usize,
            )
        };
        let mut fields = HashMap::new();
        for p in properties {
            if p.NameOffset % 2 != 0 || p.NameOffset as usize >= size as usize || p.Flags.0 & 1 != 0
            {
                continue;
            }
            let units = unsafe {
                std::slice::from_raw_parts(
                    metadata
                        .as_ptr()
                        .cast::<u8>()
                        .add(p.NameOffset as usize)
                        .cast::<u16>(),
                    (size as usize - p.NameOffset as usize) / 2,
                )
            };
            let Some(end) = units.iter().position(|v| *v == 0) else {
                continue;
            };
            let Ok(name) = String::from_utf16(&units[..end]) else {
                continue;
            };
            fields.insert(name.to_ascii_lowercase(), unsafe {
                p.Anonymous1.nonStructType.InType
            });
        }
        let has_answer = fields.get("clientpid") == Some(&8)
            && fields.get("queryname") == Some(&1)
            && fields.get("queryresults") == Some(&1);
        answers |= has_answer;
        ttl |=
            has_answer && (fields.get("ttl") == Some(&8) || fields.get("timetolive") == Some(&8));
    }
    Ok(DnsSchemaReport {
        checked_events:count as u32,has_process_answers:answers,has_ttl:ttl,
        detail:if !answers {"DNS Client manifest has no verified process/query/answer schema"} else if !ttl {"DNS Client query/answer schemas have no TTL; DNS attribution is unavailable; IP labels remain valid"} else {"DNS Client TTL metadata requires a verified answer decoder before attribution can be enabled"}.into(),
    })
}

#[derive(Debug, Clone)]
pub struct DnsAnswer {
    pub process: ProcessKey,
    pub adapter_id: Option<Id>,
    pub ip: IpAddr,
    pub name: String,
    pub observed_ms: i64,
    /// Must come from a validated response field, never a configured default.
    pub ttl_seconds: u32,
}

#[derive(Debug, Clone)]
pub struct NameLabel {
    pub name: String,
    pub evidence: NameEvidence,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    process: Option<ProcessKey>,
    adapter_id: Option<Id>,
    ip: IpAddr,
}
struct Observation {
    name: String,
    evidence: NameEvidence,
    observed_ms: i64,
    expires_ms: i64,
    expires: Instant,
}

#[derive(Default)]
pub struct NameCache {
    entries: HashMap<Key, Vec<Observation>>,
    len: usize,
}
impl NameCache {
    pub fn observe_dns(&mut self, answer: DnsAnswer) {
        self.insert(
            Key {
                process: Some(answer.process),
                adapter_id: answer.adapter_id,
                ip: answer.ip,
            },
            answer.name,
            NameEvidence::Dns,
            answer.observed_ms,
            answer.ttl_seconds,
        );
    }
    fn insert(&mut self, key: Key, name: String, evidence: NameEvidence, at: i64, ttl: u32) {
        let Some(name) = normalize_name(&name) else {
            return;
        };
        if ttl == 0 {
            return;
        }
        self.expire(at);
        let ttl_ms = i64::from(ttl) * 1000;
        let expires_ms = at.saturating_add(ttl_ms);
        let now = Instant::now();
        let Some(expires) = now.checked_add(Duration::from_secs(u64::from(ttl))) else {
            return;
        };
        let observations = self.entries.entry(key).or_default();
        if let Some(old) = observations
            .iter_mut()
            .find(|o| o.name == name && o.evidence == evidence)
        {
            if at >= old.observed_ms {
                *old = Observation {
                    name,
                    evidence,
                    observed_ms: at,
                    expires_ms,
                    expires,
                };
            }
            return;
        }
        if self.len >= CACHE_LIMIT {
            self.evict_oldest();
        }
        self.entries.entry(key).or_default().push(Observation {
            name,
            evidence,
            observed_ms: at,
            expires_ms,
            expires,
        });
        self.len += 1;
    }
    fn evict_oldest(&mut self) {
        let oldest = self
            .entries
            .iter()
            .flat_map(|(k, v)| {
                v.iter()
                    .enumerate()
                    .map(move |(i, o)| (*k, i, o.observed_ms))
            })
            .min_by_key(|(_, _, at)| *at);
        if let Some((key, index, _)) = oldest {
            let observations = self.entries.get_mut(&key).expect("existing key");
            observations.swap_remove(index);
            self.len -= 1;
            if observations.is_empty() {
                self.entries.remove(&key);
            }
        }
    }
    pub fn expire(&mut self, at: i64) {
        let now = Instant::now();
        self.len = 0;
        self.entries.retain(|_, v| {
            v.retain(|o| at < o.expires_ms && now < o.expires);
            self.len += v.len();
            !v.is_empty()
        });
    }
    /// Exact ProcessKey and adapter context for DNS. PTR is an explicitly different
    /// name source and never proves which domain the process queried.
    pub fn lookup(
        &self,
        process: Option<ProcessKey>,
        adapter_id: Option<Id>,
        ip: IpAddr,
        at: i64,
    ) -> Option<NameLabel> {
        let now = Instant::now();
        for key in [
            Key {
                process,
                adapter_id,
                ip,
            },
            Key {
                process: None,
                adapter_id,
                ip,
            },
        ] {
            let Some(entries) = self.entries.get(&key) else {
                continue;
            };
            let mut valid = entries
                .iter()
                .filter(|o| at >= o.observed_ms && at < o.expires_ms && now < o.expires);
            let Some(first) = valid.next() else {
                continue;
            };
            if valid.any(|other| other.name != first.name) {
                return None;
            }
            return Some(NameLabel {
                name: first.name.clone(),
                evidence: first.evidence,
            });
        }
        None
    }
    pub fn clear_process(&mut self, process: ProcessKey) {
        self.entries.retain(|k, _| k.process != Some(process));
        self.len = self.entries.values().map(Vec::len).sum();
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.len = 0;
    }
}

fn normalize_name(name: &str) -> Option<String> {
    let name = name.trim_end_matches('.');
    if name.is_empty()
        || name.len() > 253
        || name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "\\/:".contains(c))
        || name.split('.').any(|p| p.is_empty() || p.len() > 63)
    {
        return None;
    }
    Some(name.to_lowercase())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PtrRequest {
    ip: IpAddr,
    adapter_id: Option<Id>,
    interface_index: u32,
}
struct PtrAnswer {
    request: PtrRequest,
    name: String,
    ttl: u32,
    observed_ms: i64,
}

/// One rate-limited worker, bounded input/output queues. Construction is inert: callers
/// must explicitly request a PTR after the optional DNS feature is enabled.
pub struct PtrResolver {
    requests: SyncSender<PtrRequest>,
    answers: Receiver<PtrAnswer>,
    stop: Arc<AtomicBool>,
    recent: HashMap<PtrRequest, Instant>,
}
impl PtrResolver {
    pub fn start() -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<PtrRequest>(64);
        let (out, answers) = mpsc::sync_channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("netfacet-ptr".into())
            .spawn(move || {
                let mut next = Instant::now();
                while !stopped.load(Ordering::Acquire) {
                    let request = match rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(r) => r,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    };
                    while Instant::now() < next && !stopped.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    // This Windows resolver call is allowed to wait only on this worker.
                    if let Some((name, ttl)) = ptr_query(request.ip, request.interface_index) {
                        let at = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        if !stopped.load(Ordering::Acquire) {
                            let _ = out.try_send(PtrAnswer {
                                request,
                                name,
                                ttl,
                                observed_ms: at,
                            });
                        }
                    }
                    next = Instant::now() + Duration::from_secs(1);
                }
            })?;
        Ok(Self {
            requests: tx,
            answers,
            stop,
            recent: HashMap::new(),
        })
    }
    /// Returns false for a full queue, disallowed address, or request cooldown. It never waits.
    pub fn request(&mut self, ip: IpAddr, adapter_id: Option<Id>, interface_index: u32) -> bool {
        if ip.is_unspecified() || ip.is_multicast() || ip.is_loopback() {
            return false;
        }
        let key = PtrRequest {
            ip,
            adapter_id,
            interface_index,
        };
        let now = Instant::now();
        if self
            .recent
            .get(&key)
            .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(60))
        {
            return false;
        }
        if self.recent.len() >= CACHE_LIMIT {
            self.recent
                .retain(|_, at| now.duration_since(*at) < Duration::from_secs(60));
            if self.recent.len() >= CACHE_LIMIT {
                return false;
            }
        }
        match self.requests.try_send(key) {
            Ok(()) => {
                self.recent.insert(key, now);
                true
            }
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }
    /// Poll once per aggregation tick; only validated PTR records and their real TTL enter cache.
    pub fn drain(&mut self, cache: &mut NameCache) {
        for answer in self.answers.try_iter().take(64) {
            cache.insert(
                Key {
                    process: None,
                    adapter_id: answer.request.adapter_id,
                    ip: answer.request.ip,
                },
                answer.name,
                NameEvidence::Ptr,
                answer.observed_ms,
                answer.ttl,
            );
        }
    }
}
impl Drop for PtrResolver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn reverse_name(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v) => {
            let b = v.octets();
            format!("{}.{}.{}.{}.in-addr.arpa.", b[3], b[2], b[1], b[0])
        }
        IpAddr::V6(v) => {
            let mut name = String::with_capacity(73);
            for b in v.octets().into_iter().rev() {
                use std::fmt::Write;
                let _ = write!(name, "{:x}.{:x}.", b & 15, b >> 4);
            }
            name.push_str("ip6.arpa.");
            name
        }
    }
}

fn ptr_query(ip: IpAddr, interface_index: u32) -> Option<(String, u32)> {
    use windows::Win32::NetworkManagement::Dns::*;
    let wide: Vec<u16> = reverse_name(ip).encode_utf16().chain(Some(0)).collect();
    let request = DNS_QUERY_REQUEST {
        Version: 1,
        QueryName: windows::core::PCWSTR(wide.as_ptr()),
        QueryType: DNS_TYPE_PTR.0,
        InterfaceIndex: interface_index,
        ..Default::default()
    };
    let mut result = DNS_QUERY_RESULT {
        Version: 1,
        ..Default::default()
    };
    let status = unsafe { DnsQueryEx(&request, &mut result, None) };
    struct Records(*mut DNS_RECORDA);
    impl Drop for Records {
        fn drop(&mut self) {
            unsafe {
                DnsFree(Some(self.0.cast()), DnsFreeRecordList);
            }
        }
    }
    let records = Records(result.pQueryRecords);
    if status != 0 || result.QueryStatus != 0 || records.0.is_null() {
        return None;
    }
    let mut current = records.0.cast::<DNS_RECORDW>();
    let mut found: Option<(String, u32)> = None;
    for _ in 0..256 {
        if current.is_null() {
            return found;
        }
        let r = unsafe { &*current };
        if r.wType == DNS_TYPE_PTR.0
            && r.dwTtl > 0
            && r.wDataLength as usize >= std::mem::size_of::<DNS_PTR_DATAW>()
        {
            let pointer = unsafe { r.Data.PTR.pNameHost };
            if pointer.is_null() {
                return None;
            }
            let mut length = 0;
            while length <= 253 && unsafe { *pointer.0.add(length) } != 0 {
                length += 1;
            }
            if length > 253 {
                return None;
            }
            let name = String::from_utf16(unsafe { std::slice::from_raw_parts(pointer.0, length) })
                .ok()?;
            let name = normalize_name(&name)?;
            if let Some((old, ttl)) = &mut found {
                if *old != name {
                    return None;
                }
                *ttl = (*ttl).min(r.dwTtl);
            } else {
                found = Some((name, r.dwTtl));
            }
        }
        current = r.pNext;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dns_ttl_process_network_ambiguity_and_capacity_are_evidence_bound() {
        let process = ProcessKey {
            pid: 3,
            start_time_utc: 1,
        };
        let ip = "192.0.2.1".parse().unwrap();
        let mut cache = NameCache::default();
        let answer = DnsAnswer {
            process,
            adapter_id: Some(5),
            ip,
            name: "Example.test.".into(),
            observed_ms: 100,
            ttl_seconds: 2,
        };
        cache.observe_dns(answer.clone());
        assert_eq!(
            cache.lookup(Some(process), Some(5), ip, 100).unwrap().name,
            "example.test"
        );
        assert!(
            cache
                .lookup(
                    Some(ProcessKey {
                        start_time_utc: 2,
                        ..process
                    }),
                    Some(5),
                    ip,
                    100
                )
                .is_none()
        );
        assert!(cache.lookup(Some(process), Some(6), ip, 100).is_none());
        assert!(cache.lookup(Some(process), Some(5), ip, 99).is_none());
        assert!(cache.lookup(Some(process), Some(5), ip, 2100).is_none());
        cache.observe_dns(DnsAnswer {
            name: "other.test".into(),
            ..answer.clone()
        });
        assert!(cache.lookup(Some(process), Some(5), ip, 101).is_none());
        cache.clear();
        for n in 0..CACHE_LIMIT + 10 {
            cache.observe_dns(DnsAnswer {
                name: format!("host{n}.test"),
                ..answer.clone()
            });
        }
        assert_eq!(cache.len, CACHE_LIMIT);
        cache.expire(2100);
        assert_eq!(cache.len, 0);
    }
    #[test]
    fn ptr_keeps_its_own_evidence_and_zero_ttl_never_enters_cache() {
        let ip = "192.0.2.1".parse().unwrap();
        let mut cache = NameCache::default();
        let key = Key {
            process: None,
            adapter_id: Some(4),
            ip,
        };
        cache.insert(key, "ptr.test".into(), NameEvidence::Ptr, 100, 0);
        assert!(cache.lookup(None, Some(4), ip, 100).is_none());
        cache.insert(key, "ptr.test".into(), NameEvidence::Ptr, 100, 2);
        assert_eq!(
            cache.lookup(None, Some(4), ip, 101).unwrap().evidence,
            NameEvidence::Ptr
        );
        assert_eq!(reverse_name(ip), "1.2.0.192.in-addr.arpa.");
        assert_eq!(
            reverse_name("::1".parse().unwrap()),
            format!("1.{}ip6.arpa.", "0.".repeat(31))
        );
    }
    #[test]
    fn installed_dns_client_manifest_is_probed_without_starting_a_session() {
        let report = probe_dns_client().unwrap();
        assert!(report.checked_events > 0);
        assert!(!report.detail.is_empty());
        // This assertion checks the relation, not a particular Windows build or event id.
        assert!(!report.has_ttl || report.has_process_answers);
    }
}
