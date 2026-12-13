use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use netfacet_core::aggregate::LocalLeg;
use netfacet_protocol::ProcessKey;

use crate::{
    proxy::{EndpointSnapshot, Packet, Socket},
    unix_packet_ms,
};

// Allow one ETW flush (1 s) plus scheduling slack for lifecycle records from other CPUs.
const REORDER_MS: i64 = 1250;
const MAX_PENDING_PACKETS: usize = 65_536;
const RETENTION_MS: i64 = 30_000;
const MAX_TUPLES: usize = 65_536;
const MAX_BOUNDARIES: usize = 8;

type Tuple = [Socket; 2];

fn tuple(packet: &Packet) -> (Tuple, bool) {
    let canonical = |socket: Socket| Socket {
        address: socket.address.to_canonical(),
        ..socket
    };
    let local = canonical(packet.local);
    let remote = canonical(packet.remote);
    let reversed = (local.address, local.port) > (remote.address, remote.port);
    if reversed {
        ([remote, local], true)
    } else {
        ([local, remote], false)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Boundary {
    ticks: i64,
    pid: u32,
    reversed: bool,
    accepted: Option<bool>, // None is a Disconnect.
}

#[derive(Default)]
struct Timeline {
    boundaries: Vec<Boundary>,
    // An evicted boundary cannot be reconstructed from a late record.
    discarded_through: Option<i64>,
    last_ms: i64,
}

impl Timeline {
    fn insert(&mut self, boundary: Boundary) {
        if self.discarded_through.is_some_and(|t| boundary.ticks <= t) {
            return;
        }
        let end = self
            .boundaries
            .partition_point(|b| b.ticks <= boundary.ticks);
        if self.boundaries[..end]
            .iter()
            .rev()
            .take_while(|b| b.ticks == boundary.ticks)
            .any(|b| *b == boundary)
        {
            return;
        }
        self.last_ms = self.last_ms.max(unix_packet_ms(boundary.ticks));
        self.boundaries.insert(end, boundary);
        if self.boundaries.len() > MAX_BOUNDARIES {
            self.discarded_through = Some(self.boundaries.remove(0).ticks);
        }
    }

    fn pair(&self, ticks: i64, reversed: bool) -> Option<[Boundary; 2]> {
        let n = self.boundaries.partition_point(|b| b.ticks <= ticks);
        let opens = self.boundaries.get(n.checked_sub(2)?..n)?;
        let [first, second] = [opens[0], opens[1]];
        if first.reversed == second.reversed
            || first.accepted.is_none()
            || second.accepted.is_none()
            || first.accepted == second.accepted
            || self.discarded_through.is_some_and(|t| first.ticks <= t)
        {
            return None;
        }
        // The two most recent transitions must open opposite legs. A previous leg
        // cannot still be open, or the newer open could pair with a reused tuple.
        let previous = &self.boundaries[..n - 2];
        for open in opens {
            let mut prior = previous
                .iter()
                .rev()
                .filter(|b| b.reversed == open.reversed);
            if let Some(close) = prior.next() {
                if close.accepted.is_some() || close.ticks >= first.ticks {
                    return None;
                }
                if prior
                    .next()
                    .is_some_and(|old| old.accepted.is_some() && old.pid != close.pid)
                {
                    return None;
                }
            } else if self.discarded_through.is_some() {
                return None;
            }
        }
        Some(if first.reversed == reversed {
            [first, second]
        } else {
            [second, first]
        })
    }
}

#[derive(Default)]
pub(crate) struct LocalTcp {
    timelines: HashMap<Tuple, Timeline>,
    pending: VecDeque<(Packet, Instant)>,
}

impl LocalTcp {
    pub(crate) fn defer(&mut self, packet: Packet) -> bool {
        if self.pending.len() == MAX_PENDING_PACKETS {
            return false;
        }
        self.pending.push_back((packet, Instant::now()));
        true
    }

    pub(crate) fn ready(&mut self, now: i64, drained: bool) -> Option<Packet> {
        if drained
            || self.pending.front().is_some_and(|(p, queued)| {
                unix_packet_ms(p.ticks) <= now - REORDER_MS
                    || queued.elapsed() >= Duration::from_millis(REORDER_MS as u64)
            })
        {
            self.pending.pop_front().map(|(packet, _)| packet)
        } else {
            None
        }
    }

    pub(crate) fn is_drained(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.timelines.clear();
    }

    pub(crate) fn expire(&mut self, now: i64) {
        self.timelines
            .retain(|_, flow| now.saturating_sub(flow.last_ms) < RETENTION_MS);
    }

    pub(crate) fn record(
        &mut self,
        packet: &Packet,
        accepted: Option<bool>,
        endpoints: &EndpointSnapshot,
    ) {
        if !endpoints.local_tcp(packet) {
            return;
        }
        let (tuple, reversed) = tuple(packet);
        if tuple[0] == tuple[1]
            || (self.timelines.len() == MAX_TUPLES && !self.timelines.contains_key(&tuple))
        {
            return;
        }
        self.timelines.entry(tuple).or_default().insert(Boundary {
            ticks: packet.ticks,
            pid: packet.pid,
            reversed,
            accepted,
        });
    }

    pub(crate) fn classify(
        &mut self,
        packet: &Packet,
        endpoints: &EndpointSnapshot,
        process: Option<ProcessKey>,
        process_at: impl Fn(u32, i64) -> Option<ProcessKey>,
        is_proxy_core: impl Fn(ProcessKey) -> Option<bool>,
    ) -> LocalLeg {
        if !endpoints.local_tcp(packet) {
            return endpoints.classify(packet, process, |p| is_proxy_core(p) == Some(true));
        }
        let (tuple, reversed) = tuple(packet);
        if let Some(flow) = self.timelines.get_mut(&tuple) {
            flow.last_ms = flow.last_ms.max(unix_packet_ms(packet.ticks));
            let Some([own, peer]) = flow.pair(packet.ticks, reversed) else {
                return LocalLeg::Unresolved;
            };
            let (Some(process), Some(other)) = (process, process_at(peer.pid, peer.ticks)) else {
                return LocalLeg::Unresolved;
            };
            if own.pid != packet.pid
                || process_at(own.pid, own.ticks) != Some(process)
                || process_at(peer.pid, packet.ticks) != Some(other)
            {
                return LocalLeg::Unresolved;
            }
            match (is_proxy_core(process), is_proxy_core(other), own.accepted) {
                (Some(true), Some(false), Some(true)) if process != other => LocalLeg::ProxyServer,
                (Some(false), Some(true), Some(false)) if process != other => {
                    LocalLeg::ConfirmedApplication
                }
                (Some(_), Some(_), _) => LocalLeg::OtherLoopback,
                _ => LocalLeg::Unresolved,
            }
        } else {
            endpoints.classify(packet, process, |p| is_proxy_core(p) == Some(true))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::{Endpoint, Transport};

    const START: i64 = 116_444_736_020_000_000;
    fn packet(pid: u32, step: i64) -> Packet {
        let app = Socket {
            address: "127.0.0.1".parse().unwrap(),
            port: 50_000,
        };
        let proxy = Socket { port: 7890, ..app };
        let (local, remote) = if pid == 2 { (proxy, app) } else { (app, proxy) };
        Packet {
            ticks: START + step * 10_000,
            pid,
            size: 0,
            receive: false,
            transport: Transport::Tcp,
            local,
            remote,
        }
    }

    fn key(pid: u32, ticks: i64) -> Option<ProcessKey> {
        ([1, 2, 3].contains(&pid)).then_some(ProcessKey {
            pid,
            start_time_utc: if pid == 2 && ticks >= packet(2, 20).ticks {
                packet(2, 20).ticks
            } else {
                START
            },
        })
    }

    fn classify(tcp: &mut LocalTcp, p: Packet, snapshot: &EndpointSnapshot) -> LocalLeg {
        tcp.classify(&p, snapshot, key(p.pid, p.ticks), key, |p| Some(p.pid == 2))
    }

    #[test]
    fn timestamped_pair_survives_reordered_open_close_and_tuple_reuse() {
        let endpoints = EndpointSnapshot::default();
        let mut tcp = LocalTcp::default();
        assert!(tcp.defer(packet(1, 5)));
        assert!(tcp.ready(unix_packet_ms(START) + 6, false).is_none());
        for (pid, step, role) in [
            (1, 10, None),
            (2, 11, None),
            (2, 3, Some(true)),
            (1, 2, Some(false)),
            (1, 21, Some(false)),
            (2, 22, Some(true)),
        ] {
            tcp.record(&packet(pid, step), role, &endpoints);
        }
        let p = tcp
            .ready(unix_packet_ms(START) + 5 + REORDER_MS, false)
            .unwrap();
        assert_eq!(
            classify(&mut tcp, p, &endpoints),
            LocalLeg::ConfirmedApplication
        );
        assert_eq!(
            classify(&mut tcp, packet(2, 6), &endpoints),
            LocalLeg::ProxyServer
        );
        assert_eq!(
            classify(&mut tcp, packet(1, 15), &endpoints),
            LocalLeg::Unresolved
        );
        assert_eq!(
            classify(&mut tcp, packet(1, 23), &endpoints),
            LocalLeg::ConfirmedApplication
        );
        assert_eq!(
            classify(&mut tcp, packet(3, 23), &endpoints),
            LocalLeg::Unresolved
        );
        assert_eq!(
            tcp.classify(&packet(2, 23), &endpoints, key(2, START), key, |_| Some(
                true
            )),
            LocalLeg::Unresolved
        );
        assert_eq!(
            tcp.classify(&packet(1, 23), &endpoints, key(1, START), key, |_| Some(
                false
            )),
            LocalLeg::OtherLoopback
        );
        assert_eq!(
            tcp.classify(
                &packet(2, 23),
                &endpoints,
                key(2, packet(2, 23).ticks),
                key,
                |p| Some(p.pid == 1)
            ),
            LocalLeg::OtherLoopback
        );

        tcp.expire(unix_packet_ms(START) + 23 + RETENTION_MS);
        assert!(tcp.timelines.is_empty());
    }

    #[test]
    fn incomplete_conflicting_or_nonlocal_evidence_cannot_prove_a_leg() {
        let listener = Endpoint {
            process: key(2, START),
            transport: Transport::Tcp,
            local: packet(2, 0).local,
            remote: None,
            listening: true,
        };
        let mut endpoints = EndpointSnapshot {
            at_ms: unix_packet_ms(START),
            endpoints: vec![listener],
            ..Default::default()
        };
        let mut tcp = LocalTcp::default();
        assert_eq!(
            classify(&mut tcp, packet(1, 5), &endpoints),
            LocalLeg::Unresolved
        );
        tcp.record(&packet(1, 2), Some(false), &endpoints);
        assert_eq!(
            classify(&mut tcp, packet(1, 5), &endpoints),
            LocalLeg::Unresolved
        );
        tcp.record(
            &Packet {
                local: Socket {
                    port: 7891,
                    ..packet(2, 0).local
                },
                ..packet(2, 3)
            },
            Some(true),
            &endpoints,
        );
        assert_eq!(
            classify(&mut tcp, packet(1, 5), &endpoints),
            LocalLeg::Unresolved
        );

        tcp.record(&packet(2, 3), Some(true), &endpoints);
        tcp.record(&packet(1, 4), Some(false), &endpoints);
        assert_eq!(
            classify(&mut tcp, packet(1, 5), &endpoints),
            LocalLeg::Unresolved
        );

        let link_local = "fe80::100".parse().unwrap();
        let local_v6 = "2001:db8::100".parse().unwrap();
        for (ip, local, expected) in [
            (link_local, true, LocalLeg::Unresolved),
            (local_v6, false, LocalLeg::Remote),
            (local_v6, true, LocalLeg::ConfirmedApplication),
        ] {
            endpoints.local_addresses = if local { vec![ip] } else { vec![] };
            let with_ip = |pid, step| {
                let mut p = packet(pid, step);
                p.local.address = ip;
                p.remote.address = ip;
                p
            };
            tcp.record(&with_ip(1, 2), Some(false), &endpoints);
            tcp.record(&with_ip(2, 3), Some(true), &endpoints);
            assert_eq!(classify(&mut tcp, with_ip(1, 5), &endpoints), expected);
        }
    }
}
