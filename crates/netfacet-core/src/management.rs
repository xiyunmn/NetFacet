//! Durable firewall intentions and device identity. No Windows calls belong here.
use std::{
    collections::{BTreeSet, HashMap},
    hash::{Hash, Hasher},
    net::IpAddr,
};

use netfacet_protocol::*;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    CoreError, Result, invalid,
    store::{Store, save_meta},
};

#[derive(Debug, Clone)]
pub struct FirewallIntent {
    pub id: Id,
    /// This is the exact persisted OS name, including names created by older builds.
    pub os_name: String,
    pub desired: FirewallSpec,
    pub delete: bool,
    /// An enable/disable intention must not overwrite externally changed match conditions.
    pub enabled_only: bool,
    pub state: SyncState,
    pub last_error: Option<String>,
    pub updated_ms: i64,
}

#[derive(Debug, Clone)]
pub enum FirewallChange {
    Delete(Vec<Id>),
    SetEnabled(Vec<Id>, bool),
    DisableAll,
    DeleteAll,
}

/// A valid, link-layer-backed sighting. A hostname alone never creates an identity.
#[derive(Debug, Clone)]
pub struct DeviceObservation {
    pub mac: String,
    pub ip: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTransition {
    pub device_id: Id,
    pub presence: DevicePresence,
    pub watched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceResume {
    resumed_ms: i64,
    /// Each network starts its awake Missing interval at its first successful scan.
    first_success_ms: HashMap<Id, i64>,
    /// Preserve previously Missing identities until genuine new address evidence arrives.
    previously_missing: BTreeSet<Id>,
}

pub fn normalize_firewall_spec(spec: &FirewallSpec) -> Result<FirewallSpec> {
    let mut spec = spec.clone();
    if spec.name.trim().is_empty() || spec.name.len() > 256 || spec.name.contains('\0') {
        return Err(invalid("invalid firewall name"));
    }
    match &spec.target {
        FirewallTarget::Path(p) => {
            let b = p.as_bytes();
            if p.contains('\0')
                || p.len() > 32767
                || !(p.starts_with("\\\\")
                    || (b.len() > 3
                        && b[0].is_ascii_alphabetic()
                        && b[1] == b':'
                        && matches!(b[2], b'\\' | b'/')))
            {
                return Err(invalid("firewall target requires a full Windows path"));
            }
        }
        FirewallTarget::PackageSid(s)
            if s.starts_with("S-1-15-2-")
                && s.len() <= 256
                && s[9..]
                    .split('-')
                    .all(|v| !v.is_empty() && v.parse::<u32>().is_ok()) => {}
        FirewallTarget::PackageSid(_) => return Err(invalid("invalid package SID")),
    }
    if spec.profile_mask == 0 || spec.profile_mask & !7 != 0 {
        return Err(invalid("invalid firewall profile mask"));
    }
    if spec.protocol == FirewallProtocol::Any
        && (!spec.local_ports.is_empty() || !spec.remote_ports.is_empty())
    {
        return Err(invalid("Any protocol cannot specify ports"));
    }
    for ports in [&mut spec.local_ports, &mut spec.remote_ports] {
        if ports.len() > 256 || ports.iter().any(|r| r.first == 0 || r.first > r.last) {
            return Err(invalid("invalid firewall ports"));
        }
        ports.sort_unstable_by_key(|r| (r.first, r.last));
        let mut merged: Vec<PortRange> = Vec::new();
        for range in ports.iter().copied() {
            if let Some(previous) = merged
                .last_mut()
                .filter(|p| u32::from(range.first) <= u32::from(p.last) + 1)
            {
                previous.last = previous.last.max(range.last);
            } else {
                merged.push(range);
            }
        }
        *ports = merged;
    }
    if spec.remote_cidrs.len() > 256 {
        return Err(invalid("too many firewall CIDRs"));
    }
    for cidr in &mut spec.remote_cidrs {
        let (address, bits) = cidr
            .split_once('/')
            .ok_or_else(|| invalid("CIDR requires a prefix length"))?;
        let ip: IpAddr = address
            .parse()
            .map_err(|_| invalid("invalid firewall CIDR"))?;
        let bits: u32 = bits
            .parse()
            .map_err(|_| invalid("invalid firewall CIDR prefix"))?;
        *cidr = match ip {
            IpAddr::V4(ip) if bits <= 32 => format!(
                "{}/{}",
                std::net::Ipv4Addr::from(
                    u32::from(ip) & u32::MAX.checked_shl(32 - bits).unwrap_or(0)
                ),
                bits
            ),
            IpAddr::V6(ip) if bits <= 128 => format!(
                "{}/{}",
                std::net::Ipv6Addr::from(
                    u128::from(ip) & u128::MAX.checked_shl(128 - bits).unwrap_or(0)
                ),
                bits
            ),
            _ => return Err(invalid("invalid firewall CIDR prefix")),
        };
    }
    spec.remote_cidrs.sort();
    spec.remote_cidrs.dedup();
    Ok(spec)
}

impl Store {
    pub fn firewall_revision(&self) -> Revision {
        self.meta.firewall_revision
    }
    pub fn firewall_management_enabled(&self) -> bool {
        self.meta.management_enabled
    }

    /// Families came from verified process identities; arbitrary caller SIDs are not trusted.
    pub fn firewall_package_families(&self) -> Result<Vec<String>> {
        Ok(self.conn.prepare("SELECT DISTINCT msix_key FROM apps WHERE app_kind='store' AND msix_key IS NOT NULL")?.query_map([], |r| r.get(0))?.collect::<std::result::Result<Vec<_>,_>>()?)
    }

    pub fn firewall_intents(&self) -> Result<Vec<FirewallIntent>> {
        let mut q = self.conn.prepare("SELECT id,os_name,spec_json,operation,sync_state,last_error,updated_ms FROM firewall_rules ORDER BY id")?;
        let raw = q
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        raw.into_iter()
            .map(|(id, os_name, json, op, state, last_error, updated_ms)| {
                Ok(FirewallIntent {
                    id,
                    os_name,
                    desired: serde_json::from_str(&json)?,
                    delete: op == "delete",
                    enabled_only: op == "set_enabled",
                    state: serde_json::from_value(serde_json::Value::String(state))?,
                    last_error,
                    updated_ms,
                })
            })
            .collect()
    }

    pub fn firewall_upsert(
        &mut self,
        id: Option<Id>,
        spec: &FirewallSpec,
        expected: Revision,
        now: i64,
    ) -> Result<Mutation> {
        if expected != self.meta.firewall_revision {
            return Err(CoreError::Conflict);
        }
        if !self.meta.management_enabled {
            return Err(invalid("firewall management is stopped"));
        }
        let spec = normalize_firewall_spec(spec)?;
        self.save_firewall_intent(id, &spec, false, expected, now)
    }

    pub fn firewall_set_management(
        &mut self,
        enabled: bool,
        expected: Revision,
    ) -> Result<Mutation> {
        if expected != self.meta.firewall_revision {
            return Err(CoreError::Conflict);
        }
        let mut meta = self.meta.clone();
        meta.firewall_revision += 1;
        meta.management_enabled = enabled;
        self.durable(|tx| save_meta(tx, &meta))?;
        self.meta = meta;
        Ok(Mutation {
            revision: self.meta.firewall_revision,
            affected_ids: vec![],
        })
    }

    /// One FULL transaction for all DB intentions. COM completion is deliberately separate.
    pub fn firewall_change(
        &mut self,
        change: FirewallChange,
        expected: Revision,
        now: i64,
    ) -> Result<Mutation> {
        if expected != self.meta.firewall_revision {
            return Err(CoreError::Conflict);
        }
        let all_targets = matches!(
            &change,
            FirewallChange::DisableAll | FirewallChange::DeleteAll
        );
        let all = self.firewall_intents()?;
        let (ids, enabled, delete) = match change {
            FirewallChange::Delete(ids) => (ids, None, true),
            FirewallChange::SetEnabled(ids, enabled) => (ids, Some(enabled), false),
            FirewallChange::DisableAll => (all.iter().map(|r| r.id).collect(), Some(false), false),
            FirewallChange::DeleteAll => (all.iter().map(|r| r.id).collect(), None, true),
        };
        let ids: BTreeSet<_> = ids.into_iter().collect();
        if ids.len() > 500 && !all_targets {
            return Err(invalid("too many firewall IDs"));
        }
        if ids.iter().any(|id| !all.iter().any(|r| r.id == *id)) {
            return Err(CoreError::NotFound);
        }
        let mut selected: Vec<_> = all.into_iter().filter(|r| ids.contains(&r.id)).collect();
        for row in &mut selected {
            if let Some(enabled) = enabled {
                row.desired.enabled = enabled;
            }
        }
        let mut meta = self.meta.clone();
        meta.firewall_revision += 1;
        self.durable(|tx| {
            for row in &selected {
                tx.execute("UPDATE firewall_rules SET spec_json=?2,desired_enabled=?3,operation=?4,sync_state='pending',last_error=NULL,updated_ms=?5 WHERE id=?1", params![row.id,serde_json::to_string(&row.desired)?,row.desired.enabled,if delete {"delete"} else {"set_enabled"},now])?;
            }
            save_meta(tx, &meta)
        })?;
        self.meta = meta;
        Ok(Mutation {
            revision: self.meta.firewall_revision,
            affected_ids: ids.into_iter().collect(),
        })
    }

    pub fn firewall_record_result(
        &mut self,
        intent: &FirewallIntent,
        actual: Option<&FirewallSpec>,
        error: Option<&str>,
    ) -> Result<()> {
        let current = self
            .firewall_intents()?
            .into_iter()
            .find(|r| r.id == intent.id)
            .ok_or(CoreError::NotFound)?;
        if current.updated_ms != intent.updated_ms
            || current.desired != intent.desired
            || current.delete != intent.delete
            || current.enabled_only != intent.enabled_only
        {
            return Err(CoreError::Conflict);
        }
        let state = if error.is_some() {
            "failed"
        } else if intent.delete && actual.is_none() {
            "applied"
        } else if !intent.delete && actual == Some(&intent.desired) {
            "applied"
        } else if intent.enabled_only && actual.is_some_and(|s| s.enabled == intent.desired.enabled)
        {
            "drifted"
        } else if current.state == SyncState::Pending {
            // An inspection is not execution. Retain a pending intent until COM actually
            // succeeds or reports an error; this is essential for crash recovery.
            "pending"
        } else {
            "drifted"
        };
        self.durable(|tx| {
            if intent.delete && state == "applied" {
                tx.execute("DELETE FROM firewall_rules WHERE id=?1", [intent.id])?;
            } else {
                tx.execute(
                    "UPDATE firewall_rules SET sync_state=?2,last_error=?3 WHERE id=?1",
                    params![intent.id, state, error],
                )?;
            }
            Ok(())
        })
    }

    pub fn device_update(
        &mut self,
        id: Id,
        label: Option<&str>,
        watched: Option<bool>,
    ) -> Result<()> {
        if label.is_some_and(|s| s.len() > 256 || s.contains('\0')) {
            return Err(invalid("invalid device label"));
        }
        self.durable(|tx| {
            if tx.execute("UPDATE devices SET label=COALESCE(?2,label),is_watched=COALESCE(?3,is_watched) WHERE id=?1", params![id,label,watched])? == 0 { return Err(CoreError::NotFound); }
            Ok(())
        })
    }

    pub fn device_remove(&mut self, id: Id) -> Result<()> {
        self.device_remove_many(&[id])
    }

    pub fn device_remove_many(&mut self, ids: &[Id]) -> Result<()> {
        validate_device_ids(ids)?;
        self.durable(|tx| {
            for id in ids {
                tx.execute("DELETE FROM device_addresses WHERE device_id=?1", [id])?;
                if tx.execute("DELETE FROM devices WHERE id=?1", [id])? == 0 {
                    return Err(CoreError::NotFound);
                }
            }
            Ok(())
        })
    }

    pub fn device_merge(&mut self, keep: Id, remove: Id) -> Result<()> {
        self.device_merge_many(keep, &[remove])
    }

    pub fn device_merge_many(&mut self, keep: Id, remove: &[Id]) -> Result<()> {
        validate_device_ids(remove)?;
        if remove.contains(&keep) {
            return Err(invalid("merge target is also in the removal list"));
        }
        self.durable(|tx| {
            for remove in remove {
            let removed: Option<(bool,i64,i64)> = tx.query_row("SELECT is_watched,first_seen_ms,last_seen_ms FROM devices WHERE id=?1", [remove], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let (watched,first,last) = removed.ok_or(CoreError::NotFound)?;
            if tx.execute("UPDATE devices SET is_watched=(is_watched OR ?2),first_seen_ms=MIN(first_seen_ms,?3),last_seen_ms=MAX(last_seen_ms,?4) WHERE id=?1",params![keep,watched,first,last])? == 0 { return Err(CoreError::NotFound); }
            tx.execute("UPDATE device_addresses SET device_id=?1 WHERE device_id=?2",params![keep,remove])?;
            tx.execute("DELETE FROM devices WHERE id=?1", [remove])?;
            }
            Ok(())
        })
    }

    /// Call after service startup or a detected sleep/resume gap, before applying scan reports.
    /// This does not alter any device's last_seen or emit a synthetic Seen transition.
    pub fn device_resume(&mut self, now: i64, missing_after_ms: i64) -> Result<()> {
        if missing_after_ms <= 0 {
            return Err(invalid("invalid missing threshold"));
        }
        let previously_missing = self
            .device_rows(now, missing_after_ms)?
            .into_iter()
            .filter(|r| r.presence == DevicePresence::Missing)
            .map(|r| r.id)
            .collect();
        let state = DeviceResume {
            resumed_ms: now,
            first_success_ms: HashMap::new(),
            previously_missing,
        };
        let encoded = serde_json::to_string(&state)?;
        self.durable(|tx| {
            tx.execute("INSERT INTO settings(domain,revision,value_json,updated_ms) VALUES('_device_resume',0,?1,?2) ON CONFLICT(domain) DO UPDATE SET value_json=excluded.value_json,updated_ms=excluded.updated_ms",params![encoded,now])?;
            Ok(())
        })
    }

    fn device_resume_state(&self) -> Result<Option<DeviceResume>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_device_resume'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }

    /// Failed/cancelled scans may preserve valid sightings, but never advance last_success.
    pub fn device_record_scan(
        &mut self,
        network_id: Id,
        connected: bool,
        succeeded: bool,
        observations: &[DeviceObservation],
        now: i64,
        missing_after_ms: i64,
    ) -> Result<Vec<DeviceTransition>> {
        self.device_record_scan_inner(
            network_id,
            connected,
            succeeded,
            observations,
            now,
            missing_after_ms,
            None,
        )
    }

    /// Device evidence and its resulting notifications are committed together.
    pub fn device_record_scan_with_notifications(
        &mut self,
        network_id: Id,
        connected: bool,
        succeeded: bool,
        observations: &[DeviceObservation],
        now: i64,
        settings: &SettingsSnapshot,
    ) -> Result<Vec<DeviceTransition>> {
        let notifications = settings
            .discovery
            .enabled
            .then_some(&settings.notifications);
        self.device_record_scan_inner(
            network_id,
            connected,
            succeeded,
            observations,
            now,
            i64::from(settings.discovery.missing_after_minutes) * 60_000,
            notifications,
        )
    }

    fn device_record_scan_inner(
        &mut self,
        network_id: Id,
        connected: bool,
        succeeded: bool,
        observations: &[DeviceObservation],
        now: i64,
        missing_after_ms: i64,
        notification_settings: Option<&NotificationSettings>,
    ) -> Result<Vec<DeviceTransition>> {
        if missing_after_ms <= 0 {
            return Err(invalid("invalid missing threshold"));
        }
        let valid: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM networks WHERE id=?1)",
            [network_id],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(CoreError::NotFound);
        }
        let before = self.device_rows(now, missing_after_ms)?;
        let mut resume = self.device_resume_state()?;
        let resume_update = if connected && succeeded {
            if let Some(resume) = &mut resume {
                resume.first_success_ms.entry(network_id).or_insert(now);
                Some(serde_json::to_string(resume)?)
            } else {
                None
            }
        } else {
            None
        };
        let mut sightings = Vec::with_capacity(observations.len());
        for row in observations {
            let mac = normalize_mac(&row.mac)?;
            let ip: IpAddr = row.ip.parse().map_err(|_| invalid("invalid device IP"))?;
            if ip.is_unspecified() || ip.is_multicast() || ip.is_loopback() {
                return Err(invalid("invalid device IP"));
            }
            if row
                .label
                .as_ref()
                .is_some_and(|s| s.len() > 256 || s.contains('\0'))
            {
                return Err(invalid("invalid discovered label"));
            }
            sightings.push((mac, ip.to_string(), row.label.as_deref()));
        }
        let before: HashMap<_, _> = before.into_iter().map(|r| (r.id, r.presence)).collect();
        let mut meta = self.meta.clone();
        let mut notifications_changed = false;
        let transitions = self.durable(|tx| {
            let mut seen_ids = BTreeSet::new();
            if let Some(encoded)=&resume_update {
                tx.execute("UPDATE settings SET value_json=?1,updated_ms=?2 WHERE domain='_device_resume'",params![encoded,now])?;
            }
            tx.execute("INSERT INTO device_network_scans(network_id,connected,last_success_ms,last_scan_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(network_id) DO UPDATE SET connected=excluded.connected,last_success_ms=COALESCE(excluded.last_success_ms,device_network_scans.last_success_ms),last_scan_ms=excluded.last_scan_ms",params![network_id,connected,(connected && succeeded).then_some(now),now])?;
            for (mac,ip,label) in &sightings {
                let id: Option<Id> = tx.query_row("SELECT device_id FROM device_addresses WHERE network_id=?1 AND mac=?2 LIMIT 1",params![network_id,mac],|r| r.get(0)).optional()?;
                let id = if let Some(id) = id { tx.execute("UPDATE devices SET last_seen_ms=MAX(last_seen_ms,?2) WHERE id=?1",params![id,now])?; id }
                    else { tx.execute("INSERT INTO devices(label,vendor,is_watched,first_seen_ms,last_seen_ms) VALUES(?1,NULL,0,?2,?2)",params![label.unwrap_or(ip),now])?; tx.last_insert_rowid() };
                seen_ids.insert(id);
                tx.execute("INSERT INTO device_addresses VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(network_id,mac,ip) DO UPDATE SET last_seen_ms=MAX(last_seen_ms,excluded.last_seen_ms)",params![network_id,mac,ip,id,now])?;
            }
            let transitions: Vec<_> = device_rows_on(tx, resume.as_ref(), missing_after_ms)?
                .into_iter().filter_map(|r| {
                (before.get(&r.id) != Some(&r.presence)
                    && r.presence != DevicePresence::NetworkDisconnected
                    && (r.presence != DevicePresence::Seen || seen_ids.contains(&r.id))
                    && (r.presence != DevicePresence::Missing || connected && succeeded))
                    .then_some(DeviceTransition {
                        device_id: r.id,
                        presence: r.presence,
                        watched: r.watched,
                    })
                }).collect();
            if let Some(settings) = notification_settings.filter(|s| s.device_changes) {
                for transition in &transitions {
                    if settings.watched_devices_only && !transition.watched { continue; }
                    let state = &mut meta.notifications;
                    state.record(
                        format!("device:{}:{:?}:{}", transition.device_id, transition.presence, state.next_sequence()),
                        if transition.presence == DevicePresence::Missing { NotificationKind::DeviceMissing } else { NotificationKind::DeviceSeen },
                        Level::Info,
                        NotificationPayload::Device { device_id: transition.device_id, presence: transition.presence },
                        now,
                    );
                    notifications_changed = true;
                }
            }
            if notifications_changed {
                meta.notifications.write_rows(tx)?;
                save_meta(tx, &meta)?;
            }
            Ok(transitions)
        })?;
        if notifications_changed {
            self.meta = meta;
        }
        Ok(transitions)
    }

    pub fn device_rows(&self, _now: i64, missing_after_ms: i64) -> Result<Vec<DeviceRow>> {
        let resume = self.device_resume_state()?;
        device_rows_on(&self.conn, resume.as_ref(), missing_after_ms)
    }

    pub fn devices_list(
        &self,
        query: &DevicesQuery,
        now: i64,
        missing_after_ms: i64,
    ) -> Result<Page<DeviceRow>> {
        if query.search.len() > 512 || query.sort.len() > 4 {
            return Err(invalid("invalid device query"));
        }
        let mut rows = self.device_rows(now, missing_after_ms)?;
        let search = query.search.to_lowercase();
        rows.retain(|r| {
            query.presence.is_none_or(|p| p == r.presence)
                && match &query.networks {
                    NetworkSelection::AllEligible {} => true,
                    NetworkSelection::Selected { ids, .. } => {
                        r.addresses.iter().any(|a| ids.contains(&a.network_id))
                    }
                }
                && (search.is_empty()
                    || r.label.to_lowercase().contains(&search)
                    || r.addresses
                        .iter()
                        .any(|a| a.ip.contains(&search) || a.mac.contains(&search)))
        });
        if query.sort.iter().any(|s| {
            !matches!(
                s.field,
                SortField::Name | SortField::LastSeen | SortField::State
            )
        }) {
            return Err(invalid("unsupported device sort"));
        }
        rows.sort_by(|a, b| {
            for s in &query.sort {
                let order = match s.field {
                    SortField::Name => a.label.to_lowercase().cmp(&b.label.to_lowercase()),
                    SortField::LastSeen => a.last_seen_ms.cmp(&b.last_seen_ms),
                    _ => (a.presence as u8).cmp(&(b.presence as u8)),
                };
                if !order.is_eq() {
                    return if s.descending { order.reverse() } else { order };
                }
            }
            a.id.cmp(&b.id)
        });
        management_page(rows, &query.page, now)
    }
}

fn device_rows_on(
    conn: &rusqlite::Connection,
    resume: Option<&DeviceResume>,
    missing_after_ms: i64,
) -> Result<Vec<DeviceRow>> {
    let mut q = conn.prepare(
        "SELECT id,label,vendor,is_watched,first_seen_ms,last_seen_ms FROM devices ORDER BY id",
    )?;
    let mut rows = q
        .query_map([], |r| {
            Ok(DeviceRow {
                id: r.get(0)?,
                label: r.get(1)?,
                vendor: r.get(2)?,
                watched: r.get(3)?,
                presence: DevicePresence::NetworkDisconnected,
                addresses: vec![],
                first_seen_ms: r.get(4)?,
                last_seen_ms: r.get(5)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for row in &mut rows {
        let mut q = conn.prepare("SELECT a.network_id,a.mac,a.ip,a.last_seen_ms,COALESCE(s.connected,0),s.last_success_ms FROM device_addresses a LEFT JOIN device_network_scans s ON s.network_id=a.network_id WHERE a.device_id=?1 ORDER BY a.network_id,a.mac,a.ip")?;
        let addresses = q
            .query_map([row.id], |r| {
                Ok((
                    DeviceAddress {
                        network_id: r.get(0)?,
                        mac: r.get(1)?,
                        ip: r.get(2)?,
                        last_seen_ms: r.get(3)?,
                    },
                    r.get::<_, bool>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let connected = addresses.iter().any(|(_, c, _)| *c);
        // All addresses on one network use its most recent identity evidence, not an old IP alias.
        let seen = addresses.iter().any(|(a, c, s)| {
            if !*c {
                return false;
            }
            let last_seen = addresses
                .iter()
                .filter(|(b, _, _)| b.network_id == a.network_id)
                .map(|(b, _, _)| b.last_seen_ms)
                .max()
                .unwrap_or(a.last_seen_ms);
            let baseline = if let Some(resume) = &resume {
                if resume.previously_missing.contains(&row.id) && last_seen <= resume.resumed_ms {
                    return false;
                }
                match resume.first_success_ms.get(&a.network_id) {
                    Some(first) => last_seen.max(*first),
                    None => return true,
                }
            } else {
                last_seen
            };
            s.is_none_or(|success| success.saturating_sub(baseline) < missing_after_ms)
        });
        row.presence = if seen {
            DevicePresence::Seen
        } else if connected {
            DevicePresence::Missing
        } else {
            DevicePresence::NetworkDisconnected
        };
        row.addresses = addresses.into_iter().map(|(a, _, _)| a).collect();
    }
    Ok(rows)
}

fn validate_device_ids(ids: &[Id]) -> Result<()> {
    if ids.is_empty()
        || ids.len() > MAX_BATCH_IDS
        || ids.iter().any(|id| *id <= 0)
        || ids.iter().copied().collect::<BTreeSet<_>>().len() != ids.len()
    {
        return Err(invalid(
            "expected a bounded, nonempty list of unique device IDs",
        ));
    }
    Ok(())
}

fn normalize_mac(mac: &str) -> Result<String> {
    let parts: Vec<_> = mac.split([':', '-']).collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|p| p.len() != 2 || u8::from_str_radix(p, 16).is_err())
    {
        return Err(invalid("invalid device MAC"));
    }
    let bytes: Vec<_> = parts
        .iter()
        .map(|p| u8::from_str_radix(p, 16).unwrap())
        .collect();
    if bytes[0] & 1 != 0 || bytes.iter().all(|b| *b == 0) {
        return Err(invalid("device MAC must be unicast"));
    }
    Ok(parts.join(":").to_lowercase())
}

/// Content-bound cursors fail explicitly if a new scan or edit changes the result set.
/// They never silently skip or duplicate rows across a changed set.
pub fn management_page<T: Serialize + Clone>(
    rows: Vec<T>,
    page: &PageRequest,
    now: i64,
) -> Result<Page<T>> {
    if page.limit == 0 || page.limit > 500 {
        return Err(invalid("page limit must be 1..500"));
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(&rows)?.hash(&mut hash);
    let fingerprint = hash.finish();
    let (offset, as_of) = if let Some(cursor) = &page.cursor {
        if cursor.len() > 128 {
            return Err(invalid("invalid management cursor"));
        }
        let (stored, offset, as_of): (u64, usize, i64) =
            serde_json::from_str(cursor).map_err(|_| invalid("invalid management cursor"))?;
        if stored != fingerprint || now.saturating_sub(as_of) > 60_000 {
            return Err(CoreError::QueryExpired);
        }
        if offset > rows.len() {
            return Err(invalid("invalid management cursor offset"));
        }
        (offset, as_of)
    } else {
        (0, now)
    };
    let end = rows.len().min(offset + usize::from(page.limit));
    Ok(Page {
        snapshot_id: format!("management-{fingerprint:x}"),
        as_of_ms: as_of,
        rows: rows[offset..end].to_vec(),
        next_cursor: (end < rows.len()).then(|| {
            serde_json::to_string(&(fingerprint, end, as_of)).expect("cursor serialization")
        }),
    })
}
