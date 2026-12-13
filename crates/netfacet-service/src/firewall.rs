//! COM objects are created, used and released on one dedicated thread.
use netfacet_core::{
    management::{FirewallIntent, management_page, normalize_firewall_spec},
    store::Store,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
};
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        NetworkManagement::WindowsFirewall::*,
        Security::{
            Authorization::ConvertSidToStringSidW, FreeSid,
            Isolation::DeriveAppContainerSidFromAppContainerName,
        },
        System::{Com::*, Ole::IEnumVARIANT, Variant::VARIANT},
    },
    core::{BSTR, IUnknown, Interface},
};

#[derive(Debug, Clone)]
pub struct FirewallResult {
    pub intent: FirewallIntent,
    pub actual: Option<FirewallSpec>,
    pub error: Option<String>,
}
impl FirewallResult {
    pub fn row(&self) -> FirewallRow {
        let state = if self.error.is_some() {
            SyncState::Failed
        } else if self.intent.delete {
            self.intent.state
        } else if self.actual.as_ref() == Some(&self.intent.desired) {
            SyncState::Applied
        } else if self.intent.enabled_only
            && self
                .actual
                .as_ref()
                .is_some_and(|s| s.enabled == self.intent.desired.enabled)
        {
            SyncState::Drifted
        } else if self.intent.state == SyncState::Pending {
            SyncState::Pending
        } else {
            SyncState::Drifted
        };
        FirewallRow {
            id: self.intent.id,
            desired: self.intent.desired.clone(),
            actual: self.actual.clone(),
            state,
            last_error: if state == SyncState::Failed {
                self.error
                    .clone()
                    .or_else(|| self.intent.last_error.clone())
            } else {
                None
            },
        }
    }
}

type Reply = mpsc::Sender<Result<Vec<FirewallResult>, ApiError>>;
enum Command {
    Inspect(Vec<FirewallIntent>, Reply),
    Apply(Vec<FirewallIntent>, Reply),
}

pub struct FirewallWorker {
    sender: Option<SyncSender<Command>>,
    thread: Option<JoinHandle<()>>,
}

fn os_error(detail: impl Into<String>, code: Option<i64>) -> ApiError {
    ApiError {
        code: ErrorCode::OsError,
        message: detail.into(),
        native_code: code,
        related_job_id: None,
    }
}
fn com_error(e: windows::core::Error) -> ApiError {
    os_error(
        format!("Windows Firewall COM failed: {}", e.code().0),
        Some(i64::from(e.code().0)),
    )
}
fn bstr_text(value: &BSTR) -> String {
    String::from_utf16_lossy(value)
}

impl FirewallWorker {
    pub fn start() -> Result<Self, ApiError> {
        let (sender, receiver) = mpsc::sync_channel(16);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("netfacet-firewall-com".into())
            .spawn(move || {
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() };
                if let Err(e) = initialized {
                    let _ = ready_tx.send(Err(com_error(e)));
                    return;
                }
                struct Apartment;
                impl Drop for Apartment {
                    fn drop(&mut self) {
                        unsafe {
                            CoUninitialize();
                        }
                    }
                }
                let _apartment = Apartment;
                let policy: INetFwPolicy2 =
                    match unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) } {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = ready_tx.send(Err(com_error(e)));
                            return;
                        }
                    };
                let rules = match unsafe { policy.Rules() } {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = ready_tx.send(Err(com_error(e)));
                        return;
                    }
                };
                if ready_tx.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(command) = receiver.recv() {
                    let (intents, write, reply) = match command {
                        Command::Inspect(i, r) => (i, false, r),
                        Command::Apply(i, r) => (i, true, r),
                    };
                    let result = match execute(&rules, intents.clone(), write) {
                        Ok(results) => Ok(results),
                        Err(e) if write && !intents.is_empty() => Ok(intents
                            .into_iter()
                            .map(|intent| FirewallResult {
                                intent,
                                actual: None,
                                error: Some(format!(
                                    "Windows Firewall enumeration error {}",
                                    e.code().0
                                )),
                            })
                            .collect()),
                        Err(e) => Err(com_error(e)),
                    };
                    let _ = reply.send(result);
                }
            })
            .map_err(|e| os_error(e.to_string(), e.raw_os_error().map(i64::from)))?;
        ready_rx
            .recv()
            .map_err(|_| os_error("Firewall worker failed during startup", None))??;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    /// Submit outside the writer lock; receive on a task thread, then persist each result.
    pub fn submit_apply(
        &self,
        intents: Vec<FirewallIntent>,
    ) -> Result<Receiver<Result<Vec<FirewallResult>, ApiError>>, ApiError> {
        self.submit(intents, true)
    }
    pub fn submit_inspect(
        &self,
        intents: Vec<FirewallIntent>,
    ) -> Result<Receiver<Result<Vec<FirewallResult>, ApiError>>, ApiError> {
        self.submit(intents, false)
    }
    fn submit(
        &self,
        intents: Vec<FirewallIntent>,
        write: bool,
    ) -> Result<Receiver<Result<Vec<FirewallResult>, ApiError>>, ApiError> {
        let (tx, rx) = mpsc::channel();
        let command = if write {
            Command::Apply(intents, tx)
        } else {
            Command::Inspect(intents, tx)
        };
        self.sender
            .as_ref()
            .expect("live worker")
            .try_send(command)
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => ApiError {
                    code: ErrorCode::Busy,
                    message: "Firewall worker queue is full".into(),
                    native_code: None,
                    related_job_id: None,
                },
                _ => os_error("Firewall worker stopped", None),
            })?;
        Ok(rx)
    }

    pub fn inspect(&self, intents: Vec<FirewallIntent>) -> Result<Vec<FirewallResult>, ApiError> {
        self.submit_inspect(intents)?
            .recv()
            .map_err(|_| os_error("Firewall worker stopped", None))?
    }
}
impl Drop for FirewallWorker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Construct the page after inspection, without holding the SQLite writer during COM.
pub fn snapshot(
    revision: Revision,
    management_enabled: bool,
    results: &[FirewallResult],
    page: &PageRequest,
    now: i64,
) -> Result<FirewallSnapshot, ApiError> {
    let rows = results.iter().map(FirewallResult::row).collect();
    Ok(FirewallSnapshot {
        revision,
        management_enabled,
        page: management_page(rows, page, now).map_err(|e| e.api_error())?,
    })
}

/// Called before persisting an upsert. Only SID identities derived from a verified app family
/// in this database can be targeted. Creating arbitrary app-container SIDs is not accepted.
pub fn validate_target(store: &Store, spec: &FirewallSpec) -> Result<(), ApiError> {
    normalize_firewall_spec(spec).map_err(|e| e.api_error())?;
    let FirewallTarget::PackageSid(wanted) = &spec.target else {
        return Ok(());
    };
    for family in store
        .firewall_package_families()
        .map_err(|e| e.api_error())?
    {
        let wide: Vec<u16> = family.encode_utf16().chain(Some(0)).collect();
        let sid = unsafe {
            DeriveAppContainerSidFromAppContainerName(windows::core::PCWSTR(wide.as_ptr()))
        }
        .map_err(com_error)?;
        let mut text = windows::core::PWSTR::null();
        let converted = unsafe { ConvertSidToStringSidW(sid, &mut text) };
        unsafe {
            let _ = FreeSid(sid);
        }
        converted.map_err(com_error)?;
        let value = unsafe { text.to_string() };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        if value.map_err(|_| os_error("Invalid package SID text returned by Windows", None))?
            == *wanted
        {
            return Ok(());
        }
    }
    Err(ApiError {
        code: ErrorCode::NoMsixIdentity,
        message: "Package SID has no verified application identity".into(),
        native_code: None,
        related_job_id: None,
    })
}

fn execute(
    rules: &INetFwRules,
    intents: Vec<FirewallIntent>,
    write: bool,
) -> windows::core::Result<Vec<FirewallResult>> {
    if intents.is_empty() {
        return Ok(Vec::new());
    }
    let names: HashSet<_> = intents.iter().map(|i| i.os_name.as_str()).collect();
    let mut named: HashMap<String, Vec<INetFwRule>> = HashMap::new();
    let enumerator: IEnumVARIANT = unsafe { rules._NewEnum()? }.cast()?;
    loop {
        let mut values = [VARIANT::default()];
        let mut fetched = 0;
        unsafe {
            enumerator.Next(&mut values, &mut fetched).ok()?;
        }
        if fetched == 0 {
            break;
        }
        let rule: INetFwRule = if let Ok(dispatch) = IDispatch::try_from(&values[0]) {
            dispatch.cast()?
        } else {
            IUnknown::try_from(&values[0])?.cast()?
        };
        let name = bstr_text(&unsafe { rule.Name()? });
        if names.contains(name.as_str()) {
            named.entry(name).or_default().push(rule);
        }
    }
    let mut results = Vec::with_capacity(intents.len());
    for intent in intents {
        let matches = named.remove(&intent.os_name).unwrap_or_default();
        let result = (|| -> windows::core::Result<Option<FirewallSpec>> {
            // Duplicate names make INetFwRules::Remove ambiguous. Never mutate them.
            if matches.len() > 1 {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x800700b7u32 as i32,
                )));
            }
            let existing = matches.first();
            if let Some(rule) = existing {
                if bstr_text(&unsafe { rule.Grouping()? }) != "NetFacet" {
                    return Err(crate::security::denied());
                }
            }
            if write {
                if intent.delete {
                    if existing.is_some() {
                        unsafe {
                            rules.Remove(&BSTR::from(&intent.os_name))?;
                        }
                    }
                    return Ok(None);
                }
                if intent.enabled_only {
                    let rule = existing.ok_or_else(|| {
                        windows::core::Error::from_hresult(windows::core::HRESULT(
                            0x80070002u32 as i32,
                        ))
                    })?;
                    unsafe {
                        rule.SetEnabled(intent.desired.enabled.into())?;
                    }
                } else if let Some(rule) = existing {
                    set_spec(rule, &intent)?;
                } else {
                    let rule: INetFwRule =
                        unsafe { CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)? };
                    set_spec(&rule, &intent)?;
                    unsafe {
                        rules.Add(&rule)?;
                    }
                }
                let rule = unsafe { rules.Item(&BSTR::from(&intent.os_name))? };
                let actual = read_spec(&rule)?;
                if (intent.enabled_only && actual.enabled != intent.desired.enabled)
                    || (!intent.enabled_only && actual != intent.desired)
                {
                    return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                        0x8007051au32 as i32,
                    )));
                }
                return Ok(Some(actual));
            }
            existing.map(read_spec).transpose()
        })();
        match result {
            Ok(actual) => {
                let incomplete = if intent.delete {
                    actual.is_some()
                } else {
                    actual.as_ref() != Some(&intent.desired)
                };
                let error =
                    (!write && intent.state == SyncState::Failed && incomplete).then(|| {
                        intent
                            .last_error
                            .clone()
                            .unwrap_or_else(|| "Last firewall operation failed".into())
                    });
                results.push(FirewallResult {
                    intent,
                    actual,
                    error,
                });
            }
            Err(e) => {
                // A failed in-place COM update can have changed a subset of properties.
                let actual = matches.first().and_then(|r| {
                    unsafe { r.Grouping() }
                        .ok()
                        .filter(|g| bstr_text(g) == "NetFacet")
                        .and_then(|_| read_spec(r).ok())
                });
                results.push(FirewallResult {
                    intent,
                    actual,
                    error: Some(format!("Windows Firewall error {}", e.code().0)),
                });
            }
        }
    }
    Ok(results)
}

fn ports_text(ports: &[PortRange]) -> String {
    if ports.is_empty() {
        "*".into()
    } else {
        ports
            .iter()
            .map(|p| {
                if p.first == p.last {
                    p.first.to_string()
                } else {
                    format!("{}-{}", p.first, p.last)
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}
fn set_spec(rule: &INetFwRule, intent: &FirewallIntent) -> windows::core::Result<()> {
    let s = &intent.desired;
    unsafe {
        // Disable first so a partially failed edit cannot accidentally enable a broader rule.
        rule.SetEnabled(false.into())?;
        rule.SetName(&BSTR::from(&intent.os_name))?;
        rule.SetGrouping(&BSTR::from("NetFacet"))?;
        rule.SetDescription(&BSTR::from(&s.name))?;
        rule.SetServiceName(&BSTR::new())?;
        rule.SetLocalAddresses(&BSTR::from("*"))?;
        rule.SetInterfaceTypes(&BSTR::from("All"))?;
        rule.SetInterfaces(&VARIANT::default())?;
        rule.SetEdgeTraversal(false.into())?;
        if let Ok(rule2) = rule.cast::<INetFwRule2>() {
            rule2.SetEdgeTraversalOptions(0)?;
        }
        if let Ok(rule3) = rule.cast::<INetFwRule3>() {
            rule3.SetLocalUserOwner(&BSTR::new())?;
            rule3.SetLocalUserAuthorizedList(&BSTR::new())?;
            rule3.SetRemoteUserAuthorizedList(&BSTR::new())?;
            rule3.SetRemoteMachineAuthorizedList(&BSTR::new())?;
            rule3.SetSecureFlags(0)?;
        }
        // Clear ports while the old protocol still supports ports, before changing protocol.
        if matches!(rule.Protocol()?, 6 | 17) {
            rule.SetLocalPorts(&BSTR::from("*"))?;
            rule.SetRemotePorts(&BSTR::from("*"))?;
        }
        rule.SetProtocol(match s.protocol {
            FirewallProtocol::Any => 256,
            FirewallProtocol::Tcp => 6,
            FirewallProtocol::Udp => 17,
        })?;
        match &s.target {
            FirewallTarget::Path(path) => {
                if let Ok(r3) = rule.cast::<INetFwRule3>() {
                    r3.SetLocalAppPackageId(&BSTR::new())?;
                }
                rule.SetApplicationName(&BSTR::from(path))?;
            }
            FirewallTarget::PackageSid(sid) => {
                rule.SetApplicationName(&BSTR::new())?;
                rule.cast::<INetFwRule3>()?
                    .SetLocalAppPackageId(&BSTR::from(sid))?;
            }
        }
        rule.SetDirection(if s.direction == FirewallDirection::Inbound {
            NET_FW_RULE_DIR_IN
        } else {
            NET_FW_RULE_DIR_OUT
        })?;
        rule.SetAction(if s.action == FirewallAction::Allow {
            NET_FW_ACTION_ALLOW
        } else {
            NET_FW_ACTION_BLOCK
        })?;
        if s.protocol != FirewallProtocol::Any {
            rule.SetLocalPorts(&BSTR::from(ports_text(&s.local_ports)))?;
            rule.SetRemotePorts(&BSTR::from(ports_text(&s.remote_ports)))?;
        }
        rule.SetRemoteAddresses(&BSTR::from(if s.remote_cidrs.is_empty() {
            "*".into()
        } else {
            s.remote_cidrs.join(",")
        }))?;
        rule.SetProfiles(i32::from(s.profile_mask))?;
        rule.SetEnabled(s.enabled.into())?;
    }
    Ok(())
}
fn parse_ports(value: String) -> windows::core::Result<Vec<PortRange>> {
    if value.is_empty() || value == "*" {
        return Ok(vec![]);
    }
    value
        .split(',')
        .map(|part| {
            let (a, b) = part
                .trim()
                .split_once('-')
                .unwrap_or((part.trim(), part.trim()));
            match (a.parse::<u16>(), b.parse::<u16>()) {
                (Ok(first), Ok(last)) if first > 0 && first <= last => {
                    Ok(PortRange { first, last })
                }
                _ => Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x8007000du32 as i32,
                ))),
            }
        })
        .collect()
}
fn address_cidrs(value: String) -> windows::core::Result<Vec<String>> {
    if value.is_empty() || value == "*" {
        return Ok(vec![]);
    }
    value
        .split(',')
        .map(|part| {
            let part = part.trim();
            if let Some((address, mask)) = part.split_once('/') {
                if mask.contains('.') {
                    let ip: std::net::Ipv4Addr =
                        mask.parse().map_err(|_| crate::security::denied())?;
                    let bits = u32::from(ip).count_ones();
                    if u32::from(ip) != u32::MAX.checked_shl(32 - bits).unwrap_or(0) {
                        return Err(crate::security::denied());
                    }
                    return Ok(format!("{address}/{bits}"));
                }
                return Ok(part.into());
            }
            let ip: std::net::IpAddr = part.parse().map_err(|_| crate::security::denied())?;
            Ok(format!("{ip}/{}", if ip.is_ipv4() { 32 } else { 128 }))
        })
        .collect()
}
fn read_spec(rule: &INetFwRule) -> windows::core::Result<FirewallSpec> {
    unsafe {
        // Additional constraints cannot be represented by FirewallSpec. Do not silently report
        // them as an exact match after an external edit.
        let interfaces = rule.Interfaces()?;
        if !rule.ServiceName()?.is_empty()
            || !matches!(bstr_text(&rule.LocalAddresses()?).as_str(), "" | "*")
            || !matches!(bstr_text(&rule.InterfaceTypes()?).as_str(), "" | "All")
            || interfaces.Anonymous.Anonymous.vt != windows::Win32::System::Variant::VT_EMPTY
            || rule.EdgeTraversal()?.as_bool()
        {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                0x8007000du32 as i32,
            )));
        }
        if let Ok(rule3) = rule.cast::<INetFwRule3>() {
            if rule3.SecureFlags()? != 0
                || !rule3.LocalUserOwner()?.is_empty()
                || !rule3.LocalUserAuthorizedList()?.is_empty()
                || !rule3.RemoteUserAuthorizedList()?.is_empty()
                || !rule3.RemoteMachineAuthorizedList()?.is_empty()
            {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x8007000du32 as i32,
                )));
            }
        }
        let package = rule
            .cast::<INetFwRule3>()
            .ok()
            .map(|r| r.LocalAppPackageId())
            .transpose()?
            .map(|v| bstr_text(&v))
            .unwrap_or_default();
        let protocol = match rule.Protocol()? {
            256 => FirewallProtocol::Any,
            6 => FirewallProtocol::Tcp,
            17 => FirewallProtocol::Udp,
            _ => return Err(crate::security::denied()),
        };
        let spec = FirewallSpec {
            name: bstr_text(&rule.Description()?),
            target: if package.is_empty() {
                FirewallTarget::Path(bstr_text(&rule.ApplicationName()?))
            } else {
                FirewallTarget::PackageSid(package)
            },
            action: if rule.Action()? == NET_FW_ACTION_ALLOW {
                FirewallAction::Allow
            } else {
                FirewallAction::Block
            },
            direction: if rule.Direction()? == NET_FW_RULE_DIR_IN {
                FirewallDirection::Inbound
            } else {
                FirewallDirection::Outbound
            },
            protocol,
            local_ports: if protocol == FirewallProtocol::Any {
                vec![]
            } else {
                parse_ports(bstr_text(&rule.LocalPorts()?))?
            },
            remote_ports: if protocol == FirewallProtocol::Any {
                vec![]
            } else {
                parse_ports(bstr_text(&rule.RemotePorts()?))?
            },
            remote_cidrs: address_cidrs(bstr_text(&rule.RemoteAddresses()?))?,
            profile_mask: (rule.Profiles()? & 7) as u8,
            enabled: rule.Enabled()?.as_bool(),
        };
        normalize_firewall_spec(&spec).map_err(|_| {
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007000du32 as i32))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_firewall_read_only_enumeration() {
        let worker = FirewallWorker::start().expect("Windows firewall COM initialization");
        assert!(worker.inspect(vec![]).unwrap().is_empty());
        // Inspect a fixture name to exercise enumeration without modifying OS rules.
        let name = format!("NetFacet-read-only-test-{}", std::process::id());
        let rows = worker
            .inspect(vec![FirewallIntent {
                id: 1,
                os_name: name.clone(),
                state: SyncState::Pending,
                delete: false,
                enabled_only: false,
                last_error: None,
                updated_ms: 0,
                desired: FirewallSpec {
                    name,
                    target: FirewallTarget::Path("C:\\Fixture\\test.exe".into()),
                    action: FirewallAction::Block,
                    direction: FirewallDirection::Outbound,
                    protocol: FirewallProtocol::Any,
                    local_ports: vec![],
                    remote_ports: vec![],
                    remote_cidrs: vec![],
                    profile_mask: 7,
                    enabled: true,
                },
            }])
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].actual.is_none());
        assert!(rows[0].error.is_none());
    }
}
