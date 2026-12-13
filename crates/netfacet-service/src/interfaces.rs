use crate::{
    proxy::{Socket, v4, v6},
    storage::RequestControl,
    win::*,
};
use netfacet_protocol::*;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
};
use windows::{
    Win32::{
        NetworkManagement::{IpHelper::*, Ndis::*},
        Networking::{NetworkListManager::*, WinSock::*},
        System::Com::*,
    },
    core::{GUID, Result},
};

#[derive(Clone)]
pub struct Prefix {
    pub address: IpAddr,
    pub bits: u8,
}
#[derive(Clone)]
pub struct Adapter {
    pub network: NetworkRow,
    pub profile: Option<NetworkRow>,
    pub luid: u64,
    pub index: u32,
    pub octets: Bytes,
    pub prefixes: Vec<Prefix>,
}
impl Adapter {
    pub(crate) fn enrich_path(&self, path: &mut NetworkPathEvidence) {
        path.adapter_id = (self.network.id > 0).then_some(self.network.id);
        path.interface_index = Some(self.index);
        path.interface_name = Some(self.network.name.clone());
        if let NetworkIdentity::Adapter { class, .. } = self.network.identity {
            path.adapter_class = Some(class);
        }
        // An observed profile ID belongs to the event. The current interface can
        // have joined another profile since that time.
        if let Some(profile) = &self.profile {
            if path.source == NetworkPathSource::SystemRoute || path.profile_id == Some(profile.id)
            {
                path.profile_id = Some(profile.id);
                path.profile_name = Some(profile.name.clone());
            }
        }
    }
}

fn route_sockaddr(address: IpAddr, scope: u32) -> SOCKADDR_INET {
    match address {
        IpAddr::V4(ip) => SOCKADDR_INET {
            Ipv4: SOCKADDR_IN {
                sin_family: AF_INET,
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(ip.octets()),
                    },
                },
                ..Default::default()
            },
        },
        IpAddr::V6(ip) => SOCKADDR_INET {
            Ipv6: SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 { Byte: ip.octets() },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: scope,
                },
                ..Default::default()
            },
        },
    }
}

fn route_address(address: SOCKADDR_INET, index: u32) -> Option<String> {
    // The discriminant and all union fields come from an initialized Win32 result.
    unsafe {
        match address.si_family {
            AF_INET => {
                let ip = v4(address.Ipv4.sin_addr.S_un.S_addr);
                (!ip.is_unspecified()).then(|| ip.to_string())
            }
            AF_INET6 => {
                let ip = Ipv6Addr::from(address.Ipv6.sin6_addr.u.Byte);
                if ip.is_unspecified() {
                    return None;
                }
                let scope = address.Ipv6.Anonymous.sin6_scope_id;
                let scope = if scope == 0 && ip.is_unicast_link_local() {
                    index
                } else {
                    scope
                };
                Some(if scope == 0 {
                    ip.to_string()
                } else {
                    format!("{ip}%{scope}")
                })
            }
            _ => None,
        }
    }
}

/// Inspect the service compartment's current route without sending traffic.
pub(crate) fn best_route(
    destination: Socket,
    scope: u32,
    control: &RequestControl,
) -> std::result::Result<Option<(u64, NetworkPathEvidence)>, ApiError> {
    control.check()?;
    let address = destination.address;
    if address.is_loopback()
        || address.is_unspecified()
        || address.is_multicast()
        || matches!(address, IpAddr::V6(ip) if ip.is_unicast_link_local() && scope == 0)
    {
        return Ok(None);
    }
    let destination = route_sockaddr(address, scope);
    let mut index = 0;
    if unsafe { GetBestInterfaceEx((&raw const destination).cast(), &mut index) } != 0 || index == 0
    {
        return Ok(None);
    }
    control.check()?;
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut best_source = SOCKADDR_INET::default();
    if unsafe {
        GetBestRoute2(
            None,
            index,
            None,
            &destination,
            0,
            &mut route,
            &mut best_source,
        )
    }
    .is_err()
    {
        return Ok(None);
    }
    let index = route.InterfaceIndex;
    let (Some(source_address), Some(destination_address)) = (
        route_address(best_source, index),
        route_address(destination, index),
    ) else {
        return Ok(None);
    };
    let mut entry = MIB_IF_ROW2 {
        InterfaceLuid: route.InterfaceLuid,
        ..Default::default()
    };
    control.check()?;
    let has_interface = unsafe { GetIfEntry2(&mut entry) }.is_ok();
    let evidence = NetworkPathEvidence {
        source: NetworkPathSource::SystemRoute,
        as_of_ms: now_ms(),
        source_address,
        destination_address,
        adapter_id: None,
        profile_id: None,
        interface_index: Some(index),
        interface_name: has_interface.then(|| string(&entry.Alias)),
        adapter_class: has_interface.then(|| adapter_class(&entry)),
        profile_name: None,
        next_hop: route_address(route.NextHop, index),
    };
    Ok(Some((unsafe { route.InterfaceLuid.Value }, evidence)))
}

fn adapter_class(row: &MIB_IF_ROW2) -> AdapterClass {
    let flags = row.InterfaceAndOperStatusFlags._bitfield;
    if row.Type == 24 {
        AdapterClass::Loopback
    } else if flags & 0x02 != 0 {
        AdapterClass::Filter
    } else if flags & 1 != 0 {
        AdapterClass::Physical
    } else {
        AdapterClass::Virtual
    }
}

#[cfg(test)]
mod classification_tests {
    use super::*;

    #[test]
    fn filter_interface_is_bit_one_not_not_authenticated() {
        let mut row = MIB_IF_ROW2 {
            Type: 6,
            ..Default::default()
        };
        for (flags, expected) in [
            (0, AdapterClass::Virtual),
            (1, AdapterClass::Physical),
            (2, AdapterClass::Filter),
            (3, AdapterClass::Filter),
            (8, AdapterClass::Virtual),
            (9, AdapterClass::Physical),
        ] {
            row.InterfaceAndOperStatusFlags._bitfield = flags;
            assert_eq!(adapter_class(&row), expected);
        }
        row.Type = 24;
        assert_eq!(adapter_class(&row), AdapterClass::Loopback);
    }
}

#[derive(Default, Clone)]
pub struct Snapshot {
    pub at_ms: i64,
    pub adapters: Vec<Adapter>,
    pub profile_error: Option<String>,
}
impl Snapshot {
    pub fn addresses(&self) -> Vec<IpAddr> {
        self.adapters
            .iter()
            .flat_map(|a| a.prefixes.iter().map(|p| p.address))
            .collect()
    }
    pub fn address_index(&self) -> HashMap<IpAddr, Option<usize>> {
        let mut index = HashMap::new();
        for (i, adapter) in self.adapters.iter().enumerate().filter(|(_, a)| a.network.connected) {
            for prefix in &adapter.prefixes {
                let slot = index.entry(prefix.address).or_insert(Some(i));
                if *slot != Some(i) {
                    *slot = None;
                }
            }
        }
        index
    }
    pub fn association(
        &self,
        index: &HashMap<IpAddr, Option<usize>>,
        local: IpAddr,
        remote: IpAddr,
        event_ms: i64,
    ) -> (Option<Id>, Option<Id>, bool, u32) {
        if (event_ms - self.at_ms).abs() > 1500 || local.is_unspecified() || local.is_loopback() {
            return (None, None, false, 0);
        }
        let Some(&Some(i)) = index.get(&local) else {
            return (None, None, false, 0);
        };
        let a = &self.adapters[i];
        let on_link = !remote.is_loopback() && a.prefixes.iter().any(|p| in_prefix(remote, p));
        (
            Some(a.network.id),
            a.profile.as_ref().map(|p| p.id),
            on_link,
            a.index,
        )
    }
}
fn in_prefix(ip: IpAddr, p: &Prefix) -> bool {
    if p.bits == 0 {
        return false;
    }
    match (ip, p.address) {
        (IpAddr::V4(ip), IpAddr::V4(local)) if p.bits <= 32 => {
            let value = u32::from(ip);
            let mask = u32::MAX.checked_shl(32 - p.bits as u32).unwrap_or(0);
            (value & mask) == (u32::from(local) & mask)
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
        }
        (IpAddr::V6(ip), IpAddr::V6(local)) if p.bits <= 128 => {
            let mask = u128::MAX.checked_shl(128 - p.bits as u32).unwrap_or(0);
            (u128::from(ip) & mask) == (u128::from(local) & mask)
                || ip.is_unicast_link_local()
                || (ip.is_multicast() && ip.octets()[1] & 0x0f <= 2)
        }
        _ => false,
    }
}
fn profiles() -> Result<HashMap<GUID, NetworkRow>> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _com = Com;
    let manager: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)? };
    let networks = unsafe { manager.GetNetworks(NLM_ENUM_NETWORK_CONNECTED)? };
    let mut result = HashMap::new();
    loop {
        let mut items = [None];
        let mut count = 0;
        unsafe {
            networks.Next(&mut items, Some(&mut count))?;
        }
        if count == 0 {
            break;
        }
        let network = items[0].take().expect("COM fetched network");
        let guid = unsafe { network.GetNetworkId()? };
        let row = NetworkRow {
            id: 0,
            name: String::from_utf16_lossy(&unsafe { network.GetName()? }),
            identity: NetworkIdentity::Profile {
                profile_guid: format!("{guid:?}"),
                ssid_bytes: None,
            },
            connected: true,
            removed: false,
            linked_ids: Vec::new(),
        };
        let connections = unsafe { network.GetNetworkConnections()? };
        loop {
            let mut items = [None];
            let mut count = 0;
            unsafe {
                connections.Next(&mut items, Some(&mut count))?;
            }
            if count == 0 {
                break;
            }
            result.insert(
                unsafe { items[0].as_ref().expect("COM connection").GetAdapterId()? },
                row.clone(),
            );
        }
    }
    Ok(result)
}
pub fn sample() -> Result<Snapshot> {
    let (profiles, profile_error) = match profiles() {
        Ok(p) => (p, None),
        Err(e) => (
            HashMap::new(),
            Some(format!("NLM unavailable: {}", e.code().0)),
        ),
    };
    let mut table = std::ptr::null_mut();
    unsafe {
        GetIfTable2(&mut table).ok()?;
    }
    struct Table(*mut std::ffi::c_void);
    impl Drop for Table {
        fn drop(&mut self) {
            unsafe {
                FreeMibTable(self.0);
            }
        }
    }
    let _table = Table(table.cast());
    let rows = unsafe {
        std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    let mut addresses = std::ptr::null_mut();
    unsafe {
        GetUnicastIpAddressTable(AF_UNSPEC, &mut addresses).ok()?;
    }
    let _addresses = Table(addresses.cast());
    let address_rows = unsafe {
        std::slice::from_raw_parts(
            (*addresses).Table.as_ptr(),
            (*addresses).NumEntries as usize,
        )
    };
    let mut snapshot = Snapshot {
        at_ms: now_ms(),
        adapters: Vec::with_capacity(rows.len()),
        profile_error,
    };
    for row in rows {
        let prefixes = address_rows
            .iter()
            .filter(|r| r.InterfaceIndex == row.InterfaceIndex)
            .filter_map(|r| unsafe {
                let ip = match r.Address.si_family {
                    AF_INET => v4(r.Address.Ipv4.sin_addr.S_un.S_addr),
                    AF_INET6 => v6(r.Address.Ipv6.sin6_addr.u.Byte),
                    _ => return None,
                };
                Some(Prefix {
                    address: ip,
                    bits: r.OnLinkPrefixLength,
                })
            })
            .collect();
        snapshot.adapters.push(Adapter {
            network: NetworkRow {
                id: 0,
                name: string(&row.Alias),
                identity: NetworkIdentity::Adapter {
                    interface_guid: format!("{:?}", row.InterfaceGuid),
                    class: adapter_class(row),
                },
                connected: row.OperStatus == IfOperStatusUp,
                removed: false,
                linked_ids: Vec::new(),
            },
            profile: profiles.get(&row.InterfaceGuid).cloned(),
            luid: unsafe { row.InterfaceLuid.Value },
            index: row.InterfaceIndex,
            octets: Bytes {
                rx: row.InOctets,
                tx: row.OutOctets,
            },
            prefixes,
        });
    }
    Ok(snapshot)
}
