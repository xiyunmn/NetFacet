//! Deterministic backend for demo mode and UI tests.

use std::collections::HashMap;

use netfacet_protocol::*;
use netfacet_protocol::validation::error as api_err;

#[derive(Debug, Clone)]
struct MockArtifact {
    name: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct MockUpload {
    expected_size: u64,
    bytes: Vec<u8>,
}

pub struct MockBackend {
    pub manage_machine: bool,
    pub rule_revision: Revision,
    pub firewall_revision: Revision,
    pub settings_revision: Revision,
    pub firewall_management_enabled: bool,
    pub simulate_etw_loss: bool,
    pub apps: Vec<AppIdentity>,
    pub rules: Vec<RuleRow>,
    pub networks: Vec<NetworkRow>,
    pub connections: Vec<ConnectionRow>,
    pub hosts: Vec<HostRow>,
    pub ports: Vec<PortRow>,
    pub firewall_rules: Vec<FirewallRow>,
    pub devices: Vec<DeviceRow>,
    pub notifications: Vec<NotificationRow>,
    pub notifications_watched: bool,
    pub settings: SettingsSnapshot,
    pub srum_status: SrumStatus,
    jobs: HashMap<u64, JobStatus>,
    artifacts: HashMap<String, MockArtifact>,
    uploads: HashMap<String, MockUpload>,
    history_pages: HashMap<String, (HistoryQuery, HistoryResult)>,
    next_history_id: u64,
    next_id: Id,
    next_seq: u64,
    next_job_id: u64,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new(true)
    }
}

impl MockBackend {
    pub fn new(manage_machine: bool) -> Self {
        let now_ms: i64 = 1_796_890_000_000;
        let apps = vec![
            AppIdentity {
                id: 1,
                display_name: "Google Chrome".into(),
                exe_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
                msix_key: None,
                kind: AppKind::Desktop,
            },
            AppIdentity {
                id: 2,
                display_name: "Mihomo".into(),
                exe_path: Some(r"D:\Tools\Proxy\mihomo.exe".into()),
                msix_key: None,
                kind: AppKind::Background,
            },
            AppIdentity {
                id: 3,
                display_name: "Steam".into(),
                exe_path: Some(r"D:\Steam\steam.exe".into()),
                msix_key: None,
                kind: AppKind::Desktop,
            },
            AppIdentity {
                id: 4,
                display_name: "Microsoft Store".into(),
                exe_path: Some(r"C:\Program Files\WindowsApps\Microsoft.WindowsStore\WinStore.App.exe".into()),
                msix_key: Some("Microsoft.WindowsStore_8wekyb3d8bbwe".into()),
                kind: AppKind::Store,
            },
            AppIdentity {
                id: 5,
                display_name: "Adobe Telemetry".into(),
                exe_path: Some(r"C:\Program Files\Adobe\CCXProcess.exe".into()),
                msix_key: None,
                kind: AppKind::Background,
            },
        ];

        let rules = vec![
            RuleRow {
                id: 101,
                draft: RuleDraft {
                    matcher: RuleMatch::Path(r"D:\Tools\Proxy\mihomo.exe".into()),
                    flags: RuleFlags {
                        is_proxy_core: true,
                        ..Default::default()
                    },
                },
                updated_ms: now_ms - 86_400_000,
            },
            RuleRow {
                id: 102,
                draft: RuleDraft {
                    matcher: RuleMatch::Exe("CCXProcess.exe".into()),
                    flags: RuleFlags {
                        exclude_from_app_total: true,
                        disable_app_capture: true,
                        ..Default::default()
                    },
                },
                updated_ms: now_ms - 43_200_000,
            },
        ];

        let networks = vec![
            NetworkRow {
                id: 10,
                name: "Home_5G".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "{11111111-1111-1111-1111-111111111111}".into(),
                    ssid_bytes: Some(b"Home_5G".to_vec()),
                },
                connected: true,
                removed: false,
                linked_ids: vec![11],
            },
            NetworkRow {
                id: 11,
                name: "Intel Wi-Fi 6E AX211".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{22222222-2222-2222-2222-222222222222}".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![10],
            },
            NetworkRow {
                id: 12,
                name: "Campus_WiFi".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "{33333333-3333-3333-3333-333333333333}".into(),
                    ssid_bytes: Some(b"Campus_WiFi".to_vec()),
                },
                connected: false,
                removed: false,
                linked_ids: vec![],
            },
            NetworkRow {
                id: 13,
                name: "Mihomo TUN".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{44444444-4444-4444-4444-444444444444}".into(),
                    class: AdapterClass::Virtual,
                },
                connected: true,
                removed: false,
                linked_ids: vec![],
            },
            NetworkRow {
                id: 14,
                name: "Cloudflare WARP".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{55555555-5555-5555-5555-555555555555}".into(),
                    class: AdapterClass::Virtual,
                },
                connected: false,
                removed: true,
                linked_ids: vec![],
            },
        ];

        let firewall_rules = vec![FirewallRow {
            id: 201,
            desired: FirewallSpec {
                name: "阻止 Adobe Telemetry 出站".into(),
                target: FirewallTarget::Path(r"C:\Program Files\Adobe\CCXProcess.exe".into()),
                action: FirewallAction::Block,
                direction: FirewallDirection::Outbound,
                protocol: FirewallProtocol::Any,
                local_ports: vec![],
                remote_ports: vec![],
                remote_cidrs: vec![],
                profile_mask: 0b111,
                enabled: true,
            },
            actual: None,
            state: SyncState::Applied,
            last_error: None,
        }];

        let devices = vec![
            DeviceRow {
                id: 301,
                label: "ASUS RT-AX88U".into(),
                vendor: Some("ASUSTek".into()),
                watched: true,
                presence: DevicePresence::Seen,
                addresses: vec![DeviceAddress {
                    network_id: 10,
                    mac: "2C:FD:A1:88:12:01".into(),
                    ip: "192.168.50.1".into(),
                    last_seen_ms: now_ms - 5_000,
                }],
                first_seen_ms: now_ms - 86_400_000 * 30,
                last_seen_ms: now_ms - 5_000,
            },
            DeviceRow {
                id: 302,
                label: "Apple TV 4K".into(),
                vendor: Some("Apple Inc.".into()),
                watched: false,
                presence: DevicePresence::Missing,
                addresses: vec![DeviceAddress {
                    network_id: 10,
                    mac: "DC:A9:04:55:18:C0".into(),
                    ip: "192.168.50.145".into(),
                    last_seen_ms: now_ms - 2_520_000,
                }],
                first_seen_ms: now_ms - 86_400_000 * 14,
                last_seen_ms: now_ms - 2_520_000,
            },
        ];

        let notifications = vec![
            NotificationRow {
                id: 401,
                kind: NotificationKind::NewApp,
                level: Level::Info,
                payload: NotificationPayload::App {
                    app_id: 1,
                    process: Some(ProcessKey {
                        pid: 6412,
                        start_time_utc: 134_150_208_001_234_567,
                    }),
                },
                first_ms: now_ms - 3_600_000,
                last_ms: now_ms - 3_500_000,
                occurrences: 3,
                read: false,
            },
            NotificationRow {
                id: 402,
                kind: NotificationKind::ProxySuggestion,
                level: Level::Info,
                payload: NotificationPayload::ProxySuggestion {
                    app_id: 2,
                    suggested_match: RuleMatch::Exe("mihomo.exe".into()),
                },
                first_ms: now_ms - 7_200_000,
                last_ms: now_ms - 7_200_000,
                occurrences: 1,
                read: true,
            },
        ];

        let connections = vec![
            ConnectionRow {
                connection_id: 501,
                app_id: Some(1),
                process: Some(ProcessKey {
                    pid: 1042,
                    start_time_utc: 134_150_208_001_000_001,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "192.168.50.22".into(),
                    port: 54120,
                },
                remote: Endpoint {
                    address: "142.250.196.78".into(),
                    port: 443,
                },
                state: ConnectionState::Established,
                adapter_id: Some(11),
                profile_id: Some(10),
                observed_from_ms: now_ms - 920_000,
                total: Amount {
                    bytes: Bytes {
                        rx: 1_840_000_000,
                        tx: 58_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: Some("rr3---sn-ogueln7z.googlevideo.com".into()),
            },
            ConnectionRow {
                connection_id: 502,
                app_id: Some(1),
                process: Some(ProcessKey {
                    pid: 1088,
                    start_time_utc: 134_150_208_001_000_088,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "127.0.0.1".into(),
                    port: 54188,
                },
                remote: Endpoint {
                    address: "127.0.0.1".into(),
                    port: 7890,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: now_ms - 600_000,
                total: Amount {
                    bytes: Bytes {
                        rx: 520_000_000,
                        tx: 112_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            ConnectionRow {
                connection_id: 503,
                app_id: Some(3),
                process: Some(ProcessKey {
                    pid: 3042,
                    start_time_utc: 134_150_208_001_000_003,
                }),
                transport: Transport::Udp,
                local: Endpoint {
                    address: "192.168.50.22".into(),
                    port: 27015,
                },
                remote: Endpoint {
                    address: "23.218.140.55".into(),
                    port: 443,
                },
                state: ConnectionState::UdpRecent,
                adapter_id: Some(11),
                profile_id: Some(10),
                observed_from_ms: now_ms - 180_000,
                total: Amount {
                    bytes: Bytes {
                        rx: 340_000_000,
                        tx: 18_500_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: Some("a23-218-140-55.deploy.static.akamaitechnologies.com".into()),
            },
            ConnectionRow {
                connection_id: 504,
                app_id: Some(2),
                process: Some(ProcessKey {
                    pid: 2042,
                    start_time_utc: 134_150_208_001_000_002,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "192.168.50.22".into(),
                    port: 55002,
                },
                remote: Endpoint {
                    address: "45.134.212.19".into(),
                    port: 8443,
                },
                state: ConnectionState::Established,
                adapter_id: Some(11),
                profile_id: Some(10),
                observed_from_ms: now_ms - 3_600_000,
                total: Amount {
                    bytes: Bytes {
                        rx: 0,
                        tx: 0,
                    },
                    availability: Availability::NoData,
                    quality_flags: 0,
                },
                host_label: None,
            },
        ];

        let hosts = vec![
            HostRow {
                app_id: Some(1),
                host: "rr3---sn-ogueln7z.googlevideo.com".into(),
                remote_ips: vec!["142.250.196.78".into()],
                evidence: NameEvidence::Ptr,
                total: Amount {
                    bytes: Bytes {
                        rx: 1_840_000_000,
                        tx: 58_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                first_seen_ms: now_ms - 7_200_000,
                last_seen_ms: now_ms - 5_000,
            },
            HostRow {
                app_id: Some(1),
                host: "20.205.243.166".into(),
                remote_ips: vec!["20.205.243.166".into()],
                evidence: NameEvidence::Ip,
                total: Amount {
                    bytes: Bytes {
                        rx: 615_000_000,
                        tx: 142_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                first_seen_ms: now_ms - 5_400_000,
                last_seen_ms: now_ms - 60_000,
            },
            HostRow {
                app_id: Some(3),
                host: "steampipe.akamaized.net".into(),
                remote_ips: vec!["23.218.140.55".into()],
                evidence: NameEvidence::Ptr,
                total: Amount {
                    bytes: Bytes {
                        rx: 1_960_000_000,
                        tx: 44_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                first_seen_ms: now_ms - 3_600_000,
                last_seen_ms: now_ms - 12_000,
            },
            HostRow {
                app_id: Some(2),
                host: "45.134.212.19".into(),
                remote_ips: vec!["45.134.212.19".into()],
                evidence: NameEvidence::Ip,
                total: Amount {
                    bytes: Bytes {
                        rx: 2_980_000_000,
                        tx: 495_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                first_seen_ms: now_ms - 10_800_000,
                last_seen_ms: now_ms - 2_000,
            },
        ];

        let ports = vec![
            PortRow {
                kind: PortKind::TcpListen,
                local: Endpoint {
                    address: "127.0.0.1".into(),
                    port: 7890,
                },
                pid: 2042,
                process: Some(ProcessKey {
                    pid: 2042,
                    start_time_utc: 134_150_208_001_000_002,
                }),
                app_id: Some(2),
                confirmed_proxy: true,
            },
            PortRow {
                kind: PortKind::UdpBound,
                local: Endpoint {
                    address: "0.0.0.0".into(),
                    port: 27015,
                },
                pid: 3042,
                process: Some(ProcessKey {
                    pid: 3042,
                    start_time_utc: 134_150_208_001_000_003,
                }),
                app_id: Some(3),
                confirmed_proxy: false,
            },
        ];

        let srum_status = SrumStatus {
            state: JobState::Succeeded,
            job_id: Some(1),
            last_run_ms: Some(now_ms - 86_400_000),
            imported_range: Some(TimeRange {
                start_ms: now_ms - 86_400_000 * 30,
                end_ms: now_ms - 86_400_000 * 7,
            }),
            cutoff_ms: Some(now_ms - 86_400_000 * 7),
            imported_rows: 1240,
            skipped_rows: 12,
            error: None,
        };

        let settings = SettingsSnapshot {
            revision: 1,
            history_time_zone: "China Standard Time".into(),
            collection: CollectionSettings::default(),
            storage: StorageSettings::default(),
            limits: LimitsSettings::default(),
            discovery: DiscoverySettings::default(),
            notifications: NotificationSettings::default(),
        };

        Self {
            manage_machine,
            rule_revision: 1,
            firewall_revision: 1,
            settings_revision: 1,
            firewall_management_enabled: true,
            simulate_etw_loss: false,
            apps,
            rules,
            networks,
            connections,
            hosts,
            ports,
            firewall_rules,
            devices,
            notifications,
            notifications_watched: false,
            settings,
            srum_status,
            jobs: HashMap::new(),
            artifacts: HashMap::new(),
            uploads: HashMap::new(),
            history_pages: HashMap::new(),
            next_history_id: 1,
            next_id: 1000,
            next_seq: 100,
            next_job_id: 10,
        }
    }

    pub fn handle(&mut self, msg: ClientMessage) -> ServerMessage {
        let request_id = msg.request_id;
        let outcome = match self.handle_request(msg) {
            Ok(reply) => Outcome::Ok(reply),
            Err(err) => Outcome::Error(err),
        };
        ServerMessage::Response {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            outcome,
        }
    }

    fn handle_request(&mut self, msg: ClientMessage) -> Result<Reply, ApiError> {
        validation::validate_envelope(&msg)?;
        validation::validate_request(&msg.request)?;
        if !self.manage_machine && validation::requires_admin(&msg.request) {
            return Err(api_err(
                ErrorCode::PermissionDenied,
                "Administrator elevation is required for this change.",
            ));
        }
        validation::validate_boundary(&msg.request)?;
        self.dispatch(msg.request)
    }

    fn validate_networks(&self, scope: Scope, sel: &NetworkSelection) -> Result<(), ApiError> {
        if let NetworkSelection::Selected { ids, .. } = sel {
            for id in ids {
                let Some(net) = self.networks.iter().find(|n| n.id == *id) else {
                    return Err(api_err(ErrorCode::NotFound, "Unknown network id."));
                };
                if let NetworkIdentity::Adapter { class, .. } = net.identity {
                    if scope == Scope::Physical && class == AdapterClass::Virtual {
                        return Err(api_err(
                            ErrorCode::InvalidNetworkForScope,
                            "Virtual adapter cannot be selected in physical scope.",
                        ));
                    }
                    if scope == Scope::Virtual && class == AdapterClass::Physical {
                        return Err(api_err(
                            ErrorCode::InvalidNetworkForScope,
                            "Physical adapter cannot be selected in virtual scope.",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn effective_flags(&self, app: &AppIdentity) -> (RuleFlags, Option<Id>) {
        let exe = app
            .exe_path
            .as_deref()
            .and_then(|p| p.rsplit('\\').next())
            .unwrap_or(&app.display_name);
        let best = self
            .rules
            .iter()
            .filter(|r| match &r.draft.matcher {
                RuleMatch::Path(p) => app.exe_path.as_deref().is_some_and(|ap| ap.eq_ignore_ascii_case(p)),
                RuleMatch::Msix(m) => app.msix_key.as_deref().is_some_and(|am| am.eq_ignore_ascii_case(m)),
                RuleMatch::Exe(e) => exe.eq_ignore_ascii_case(e),
            })
            .max_by_key(|r| {
                let prio = match r.draft.matcher {
                    RuleMatch::Path(_) => 3,
                    RuleMatch::Msix(_) => 2,
                    RuleMatch::Exe(_) => 1,
                };
                (prio, r.id)
            });
        match best {
            Some(r) => (r.draft.flags, Some(r.id)),
            None => (RuleFlags::default(), None),
        }
    }

    fn dispatch(&mut self, req: Request) -> Result<Reply, ApiError> {
        let now_ms = 1_796_890_000_000;
        match req {
            Request::PaginationRelease { target } => {
                if let PaginationTarget::History { query_id } = target {
                    self.history_pages.remove(&query_id);
                }
                Ok(Reply::Ack)
            }
            Request::Hello { .. } => Ok(Reply::Hello(Hello {
                protocol_version: PROTOCOL_VERSION,
                service_version: format!("{}-mock", env!("CARGO_PKG_VERSION")),
                service_epoch: "mock-epoch-1".into(),
                now_ms,
                history_time_zone: self.settings.history_time_zone.clone(),
                permissions: Permissions {
                    read: true,
                    manage_machine: self.manage_machine,
                },
                max_frame_bytes: MAX_FRAME_BYTES,
                components: vec![
                    ComponentStatus {
                        name: "etw".into(),
                        state: ComponentState::Running,
                        last_error: None,
                    },
                    ComponentStatus {
                        name: "interfaces".into(),
                        state: ComponentState::Running,
                        last_error: None,
                    },
                ],
            })),
            Request::NetworksList { .. } => Ok(Reply::Networks(Page {
                snapshot_id: "net-1".into(),
                as_of_ms: now_ms,
                rows: self.networks.clone(),
                next_cursor: None,
            })),
            Request::LiveSubscribe(sub) => {
                self.validate_networks(sub.traffic.scope, &sub.traffic.networks)?;
                self.next_seq += 1;
                Ok(Reply::Live(LiveAccepted {
                    subscription_id: 1,
                    stream_epoch: "mock-epoch-1".into(),
                    next_seq: self.next_seq,
                    sample_interval_ms: self.settings.collection.sample_interval_ms,
                    retained_from_ms: now_ms - 3_600_000,
                    rule_revision: self.rule_revision,
                }))
            }
            Request::LiveUnsubscribe { .. } | Request::Cancel { .. } | Request::NotificationsWatch { .. } => {
                Ok(Reply::Ack)
            }
            Request::AppsList(q) => {
                self.validate_networks(q.traffic.scope, &q.traffic.networks)?;
                if matches!(q.traffic.scope, Scope::Physical | Scope::Virtual) {
                    return Ok(Reply::Apps(Page {
                        snapshot_id: "apps-empty".into(),
                        as_of_ms: now_ms,
                        rows: Vec::new(),
                        next_cursor: None,
                    }));
                }
                let span_days = ((q.totals_range.end_ms - q.totals_range.start_ms)
                    .max(86_400_000)
                    / 86_400_000)
                    .clamp(1, 365) as u64;
                let mut rows = Vec::new();
                for app in &self.apps {
                    let (flags, rule_id) = self.effective_flags(app);
                    if q.traffic.scope == Scope::Proxy && !flags.is_proxy_core {
                        continue;
                    }
                    if q.segment == AppSegment::ProxyCore && !flags.is_proxy_core {
                        continue;
                    }
                    let (base_rx, base_tx, rx_rate, tx_rate, avail) = match app.id {
                        1 => (3_500_000_000_u64, 420_000_000_u64, Some(3_800_000.0), Some(350_000.0), Availability::Complete),
                        2 => {
                            if q.traffic.scope == Scope::Proxy {
                                // Authentic Scope::Proxy egress totals & live rates
                                (4_950_000_000_u64, 810_000_000_u64, Some(5_400_000.0), Some(850_000.0), Availability::Complete)
                            } else if flags.is_proxy_core {
                                // Distinct historical pre-marking Scope::App facts (never equal to Scope::Proxy!)
                                (120_000_000_u64, 18_000_000_u64, Some(0.0), Some(0.0), Availability::Complete)
                            } else {
                                (4_950_000_000_u64, 810_000_000_u64, Some(5_400_000.0), Some(850_000.0), Availability::Complete)
                            }
                        }
                        3 => (2_230_000_000_u64, 125_000_000_u64, Some(2_100_000.0), Some(180_000.0), Availability::Complete),
                        // Zero traffic with complete coverage -> 0 B/s (not NoData!)
                        4 => (0_u64, 0_u64, Some(0.0), Some(0.0), Availability::Complete),
                        // Capture disabled -> rate is None & Availability::Disabled
                        _ => (14_000_000_u64, 46_000_000_u64, None, None, Availability::Disabled),
                    };
                    let rx = base_rx.saturating_mul(span_days);
                    let tx = base_tx.saturating_mul(span_days);
                    let rate_state = if flags.disable_app_capture {
                        Availability::Disabled
                    } else {
                        avail
                    };
                    let rate = if rate_state == Availability::Disabled {
                        None
                    } else {
                        rx_rate.zip(tx_rate).map(|(r, t)| Rates {
                            rx_bytes_per_sec: r,
                            tx_bytes_per_sec: t,
                        })
                    };
                    let total_avail = if q.grouping == AppGrouping::Process {
                        Availability::Partial
                    } else {
                        rate_state
                    };
                    if q.grouping == AppGrouping::Process && app.id == 1 {
                        // Emit two distinct processes for Google Chrome to exercise per-process selection.
                        let procs = [
                            (1042_u32, 134_150_208_001_000_001_i64, 2_300_000_000_u64, 280_000_000_u64, 2_500_000.0_f64, 220_000.0_f64, 18_u32),
                            (1088_u32, 134_150_208_001_000_088_i64, 1_200_000_000_u64, 140_000_000_u64, 1_300_000.0_f64, 130_000.0_f64, 10_u32),
                        ];
                        for (pid, start_time_utc, prx, ptx, prx_rate, ptx_rate, conns) in procs {
                            let prate = if rate_state == Availability::Disabled {
                                None
                            } else {
                                Some(Rates {
                                    rx_bytes_per_sec: prx_rate,
                                    tx_bytes_per_sec: ptx_rate,
                                })
                            };
                            rows.push(AppRow {
                                key: RowKey::Process(ProcessKey { pid, start_time_utc }),
                                app: app.clone(),
                                rule: EffectiveRule {
                                    rule_id,
                                    revision: self.rule_revision,
                                    flags,
                                },
                                running_processes: 1,
                                connections: conns,
                                active_last_five_seconds: true,
                                rate: prate,
                                rate_state,
                                total: Amount {
                                    bytes: Bytes { rx: prx, tx: ptx },
                                    availability: total_avail,
                                    quality_flags: 0,
                                },
                                total_share: if flags.is_proxy_core || flags.exclude_from_app_total {
                                    None
                                } else {
                                    Some(if pid == 1042 { 0.41 } else { 0.21 })
                                },
                                rank_share: Some(if pid == 1042 { 1.0 } else { 0.52 }),
                            });
                        }
                        continue;
                    }
                    let key = match q.grouping {
                        AppGrouping::App => RowKey::App(app.id),
                        AppGrouping::Process => RowKey::Process(ProcessKey {
                            pid: (app.id as u32) * 1000 + 42,
                            start_time_utc: 134_150_208_001_000_000 + app.id,
                        }),
                    };
                    rows.push(AppRow {
                        key,
                        app: app.clone(),
                        rule: EffectiveRule {
                            rule_id,
                            revision: self.rule_revision,
                            flags,
                        },
                        running_processes: if app.id <= 3 { 2 } else { 0 },
                        connections: if app.id == 1 { 28 } else { 4 },
                        active_last_five_seconds: app.id <= 3,
                        rate,
                        rate_state,
                        total: Amount {
                            bytes: Bytes { rx, tx },
                            availability: total_avail,
                            quality_flags: 0,
                        },
                        total_share: if flags.is_proxy_core || flags.exclude_from_app_total {
                            None
                        } else {
                            Some(if app.id == 1 { 0.62 } else { 0.38 })
                        },
                        rank_share: Some(if app.id == 1 { 1.0 } else { 0.6 }),
                    });
                }
                Ok(Reply::Apps(Page {
                    snapshot_id: "apps-1".into(),
                    as_of_ms: now_ms,
                    rows,
                    next_cursor: None,
                }))
            }
            Request::HistoryQuery(mut q) => {
                self.validate_networks(q.traffic.scope, &q.traffic.networks)?;
                if let Some(cursor) = q.page.cursor.take() {
                    let (id, offset) = cursor.rsplit_once(':')
                        .and_then(|(id, index)| Some((id, index.parse::<usize>().ok()?)))
                        .ok_or_else(|| api_err(ErrorCode::InvalidArgument, "Invalid history cursor."))?;
                    let (_, snapshot) = self.history_pages.get(id)
                        .filter(|(query, _)| query == &q)
                        .ok_or_else(|| api_err(ErrorCode::QueryExpired, "History query expired or changed."))?;
                    let mut result = snapshot.clone();
                    slice_history(&mut result, offset, q.page.limit)?;
                    if result.page.next_cursor.is_none() {
                        self.history_pages.remove(id);
                    }
                    return Ok(Reply::History(result));
                }
                if q.source != DataSource::Captured && q.traffic.scope != Scope::App {
                    return Err(api_err(
                        ErrorCode::UnsupportedSourceForScope,
                        "SRUM data is only available for application scope.",
                    ));
                }
                let srum_bytes = if q.source == DataSource::Captured {
                    Bytes::default()
                } else {
                    Bytes { rx: 900_000_000, tx: 110_000_000 }
                };
                let cap_bytes = Bytes { rx: 3_500_000_000, tx: 420_000_000 };
                let net_bytes = Bytes {
                    rx: cap_bytes.rx + srum_bytes.rx,
                    tx: cap_bytes.tx + srum_bytes.tx,
                };
                let srum_flags = if srum_bytes.total() > 0 { quality_flags::SRUM_COARSE } else { 0 };
                let query_id = format!("hist-mock-{}", self.next_history_id);
                self.next_history_id += 1;
                let mut result = HistoryResult {
                    query_id: query_id.clone(),
                    rule_revision: self.rule_revision,
                    time_zone: self.settings.history_time_zone.clone(),
                    effective_windows: vec![q.range],
                    resolved_grain: if q.grain == Grain::Auto { Grain::Day } else { q.grain },
                    summary: HistorySummary {
                        net: Amount {
                            bytes: net_bytes,
                            availability: Availability::Complete,
                            quality_flags: srum_flags,
                        },
                        captured: Amount {
                            bytes: cap_bytes,
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                        srum: Amount {
                            bytes: srum_bytes,
                            availability: if srum_bytes.total() > 0 {
                                Availability::Complete
                            } else {
                                Availability::NoData
                            },
                            quality_flags: srum_flags,
                        },
                        excluded_bytes: Bytes { rx: 14_000_000, tx: 46_000_000 },
                        hidden_bytes: Bytes::default(),
                        covered_ms: (q.range.end_ms - q.range.start_ms).max(0) as u64,
                        requested_ms: (q.range.end_ms - q.range.start_ms).max(0) as u64,
                    },
                    page: Page {
                        snapshot_id: query_id.clone(),
                        as_of_ms: now_ms,
                        rows: vec![
                            HistoryRow {
                                interval: q.range,
                                local_label: "2026-12-10".into(),
                                utc_offset_minutes: 480,
                                key: Some(if matches!(q.traffic.scope, Scope::Physical | Scope::Virtual) {
                                    GroupKey::Interface(if q.traffic.scope == Scope::Virtual { 13 } else { 11 })
                                } else {
                                    GroupKey::App(1)
                                }),
                                label: Some(if matches!(q.traffic.scope, Scope::Physical | Scope::Virtual) {
                                    "Intel Wi-Fi 6E AX211".into()
                                } else {
                                    "Google Chrome".into()
                                }),
                                amount: Amount {
                                    bytes: net_bytes,
                                    availability: Availability::Complete,
                                    quality_flags: srum_flags,
                                },
                            },
                            HistoryRow {
                                interval: TimeRange {
                                    start_ms: q.range.start_ms - 86_400_000,
                                    end_ms: q.range.start_ms,
                                },
                                local_label: "2026-12-09".into(),
                                utc_offset_minutes: 480,
                                key: None,
                                label: None,
                                amount: Amount {
                                    bytes: Bytes::default(),
                                    availability: Availability::NoData,
                                    quality_flags: 0,
                                },
                            },
                        ],
                        next_cursor: None,
                    },
                };
                if result.page.rows.len() > usize::from(q.page.limit) {
                    if self.history_pages.len() >= 2 {
                        return Err(api_err(ErrorCode::Busy, "Two history snapshots are active."));
                    }
                    let limit = q.page.limit;
                    self.history_pages.insert(query_id, (q, result.clone()));
                    slice_history(&mut result, 0, limit)?;
                }
                Ok(Reply::History(result))
            }
            Request::HistoryExport { query_id, columns } => {
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                let artifact_id = format!("art-hist-{job_id}");
                let header = if columns.is_empty() {
                    "interval,label,rx_bytes,tx_bytes".to_string()
                } else {
                    columns.join(",")
                };
                let csv = format!("{header}\n2026-12-10,Google Chrome,3500000000,420000000\n# query_id={query_id}\n");
                self.artifacts.insert(
                    artifact_id.clone(),
                    MockArtifact {
                        name: format!("netfacet-history-{query_id}.csv"),
                        bytes: csv.into_bytes(),
                    },
                );
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::HistoryExport,
                        state: JobState::Succeeded,
                        completed_units: 1,
                        total_units: Some(1),
                        artifact_id: Some(artifact_id),
                        error: None,
                    },
                );
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::HistoryExport,
                }))
            }
            Request::ConnectionsLive(q) => {
                let mut rows = self.connections.clone();
                if let NetworkSelection::Selected { ids, include_unknown } = &q.networks {
                    rows.retain(|r| {
                        r.adapter_id.is_some_and(|id| ids.contains(&id))
                            || r.profile_id.is_some_and(|id| ids.contains(&id))
                            || (*include_unknown && r.adapter_id.is_none() && r.profile_id.is_none())
                    });
                }
                if !q.app_ids.is_empty() {
                    rows.retain(|r| r.app_id.is_some_and(|id| q.app_ids.contains(&id)));
                }
                if let Some(t) = q.transport {
                    rows.retain(|r| r.transport == t);
                }
                if !q.states.is_empty() {
                    rows.retain(|r| q.states.contains(&r.state));
                }
                if !q.search.is_empty() {
                    let kw = q.search.to_lowercase();
                    rows.retain(|r| {
                        format!(
                            "{}:{} {}:{} {} {}",
                            r.local.address,
                            r.local.port,
                            r.remote.address,
                            r.remote.port,
                            r.process.map(|p| p.pid.to_string()).unwrap_or_default(),
                            r.host_label.as_deref().unwrap_or("")
                        )
                        .to_lowercase()
                        .contains(&kw)
                    });
                }
                Ok(Reply::Connections(Page {
                    snapshot_id: "conn-1".into(),
                    as_of_ms: now_ms,
                    rows,
                    next_cursor: None,
                }))
            }
            Request::HostsHistory(q) => {
                self.validate_networks(q.traffic.scope, &q.traffic.networks)?;
                let span_days = ((q.range.end_ms - q.range.start_ms)
                    .max(86_400_000)
                    / 86_400_000)
                    .clamp(1, 365) as u64;
                let mut rows = self.hosts.clone();
                if span_days > 1 {
                    for r in &mut rows {
                        r.total.bytes.rx = r.total.bytes.rx.saturating_mul(span_days);
                        r.total.bytes.tx = r.total.bytes.tx.saturating_mul(span_days);
                    }
                }
                if !q.traffic.app_ids.is_empty() {
                    rows.retain(|r| r.app_id.is_some_and(|id| q.traffic.app_ids.contains(&id)));
                }
                if !q.search.trim().is_empty() {
                    let kw = q.search.trim().to_ascii_lowercase();
                    rows.retain(|r| {
                        r.host.to_ascii_lowercase().contains(&kw)
                            || r.remote_ips.iter().any(|ip| ip.contains(&kw))
                    });
                }
                Ok(Reply::Hosts(Page {
                    snapshot_id: "hosts-1".into(),
                    as_of_ms: now_ms,
                    rows,
                    next_cursor: None,
                }))
            }
            Request::PortsLocal(q) => {
                let mut rows = self.ports.clone();
                if !q.app_ids.is_empty() {
                    rows.retain(|r| r.app_id.is_some_and(|id| q.app_ids.contains(&id)));
                }
                if let Some(kind) = q.kind {
                    rows.retain(|r| r.kind == kind);
                }
                if !q.search.trim().is_empty() {
                    let kw = q.search.trim().to_ascii_lowercase();
                    rows.retain(|r| {
                        format!("{}:{} {}", r.local.address, r.local.port, r.pid)
                            .to_ascii_lowercase()
                            .contains(&kw)
                    });
                }
                Ok(Reply::Ports(Page {
                    snapshot_id: "ports-1".into(),
                    as_of_ms: now_ms,
                    rows,
                    next_cursor: None,
                }))
            }
            Request::RulesList => Ok(Reply::Rules(RulesSnapshot {
                revision: self.rule_revision,
                rows: self.rules.clone(),
            })),
            Request::RulesPreview { id, draft } => {
                let matched_apps: Vec<AppIdentity> = self
                    .apps
                    .iter()
                    .filter(|app| match &draft.matcher {
                        RuleMatch::Path(p) => app
                            .exe_path
                            .as_deref()
                            .is_some_and(|ap| ap.eq_ignore_ascii_case(p.trim())),
                        RuleMatch::Msix(m) => app
                            .msix_key
                            .as_deref()
                            .is_some_and(|am| am.eq_ignore_ascii_case(m.trim())),
                        RuleMatch::Exe(e) => {
                            let exe = app
                                .exe_path
                                .as_deref()
                                .and_then(|p| p.rsplit('\\').next())
                                .unwrap_or(&app.display_name);
                            exe.eq_ignore_ascii_case(e.trim())
                        }
                    })
                    .cloned()
                    .collect();
                let duplicate_rule_id = self
                    .rules
                    .iter()
                    .find(|r| {
                        Some(r.id) != id
                            && match (&r.draft.matcher, &draft.matcher) {
                                (RuleMatch::Path(a), RuleMatch::Path(b)) => {
                                    a.trim().eq_ignore_ascii_case(b.trim())
                                }
                                (RuleMatch::Msix(a), RuleMatch::Msix(b)) => {
                                    a.trim().eq_ignore_ascii_case(b.trim())
                                }
                                (RuleMatch::Exe(a), RuleMatch::Exe(b)) => {
                                    a.trim().eq_ignore_ascii_case(b.trim())
                                }
                                _ => false,
                            }
                    })
                    .map(|r| r.id);
                let total_matches = matched_apps.len() as u32;
                Ok(Reply::RulePreview(RulePreview {
                    normalized: draft,
                    duplicate_rule_id,
                    matched_apps,
                    total_matches,
                }))
            }
            Request::RulesUpsert { id, draft, expected_revision } => {
                if expected_revision != self.rule_revision {
                    return Err(api_err(ErrorCode::Conflict, "Rule revision mismatch."));
                }
                self.rule_revision += 1;
                let affected_id = if let Some(existing_id) = id {
                    let row = self
                        .rules
                        .iter_mut()
                        .find(|r| r.id == existing_id)
                        .ok_or_else(|| api_err(ErrorCode::NotFound, "Rule not found."))?;
                    row.draft = draft;
                    row.updated_ms = now_ms;
                    existing_id
                } else {
                    self.next_id += 1;
                    let new_id = self.next_id;
                    self.rules.push(RuleRow {
                        id: new_id,
                        draft,
                        updated_ms: now_ms,
                    });
                    new_id
                };
                Ok(Reply::Mutation(Mutation {
                    revision: self.rule_revision,
                    affected_ids: vec![affected_id],
                }))
            }
            Request::RulesDelete { ids, expected_revision } => {
                if expected_revision != self.rule_revision {
                    return Err(api_err(ErrorCode::Conflict, "Rule revision mismatch."));
                }
                let before = self.rules.len();
                self.rules.retain(|r| !ids.contains(&r.id));
                if self.rules.len() != before {
                    self.rule_revision += 1;
                }
                Ok(Reply::Mutation(Mutation {
                    revision: self.rule_revision,
                    affected_ids: ids,
                }))
            }
            Request::RulesPatchApps { app_ids, patch, expected_revision } => {
                if expected_revision != self.rule_revision {
                    return Err(api_err(ErrorCode::Conflict, "Rule revision mismatch."));
                }
                let mut affected = Vec::new();
                for app_id in app_ids {
                    let app = self
                        .apps
                        .iter()
                        .find(|a| a.id == app_id)
                        .cloned()
                        .ok_or_else(|| api_err(ErrorCode::NotFound, "Unknown app."))?;
                    let (mut flags, _) = self.effective_flags(&app);
                    if let Some(v) = patch.hide_from_ranking { flags.hide_from_ranking = v; }
                    if let Some(v) = patch.exclude_from_app_total { flags.exclude_from_app_total = v; }
                    if let Some(v) = patch.is_proxy_core { flags.is_proxy_core = v; }
                    if let Some(v) = patch.disable_app_capture { flags.disable_app_capture = v; }
                    let path = app.exe_path.unwrap_or(app.display_name);
                    if let Some(existing) = self.rules.iter_mut().find(|r| matches!(&r.draft.matcher, RuleMatch::Path(p) if p.eq_ignore_ascii_case(&path))) {
                        existing.draft.flags = flags;
                        existing.updated_ms = now_ms;
                        affected.push(existing.id);
                    } else {
                        self.next_id += 1;
                        let new_id = self.next_id;
                        self.rules.push(RuleRow {
                            id: new_id,
                            draft: RuleDraft {
                                matcher: RuleMatch::Path(path),
                                flags,
                            },
                            updated_ms: now_ms,
                        });
                        affected.push(new_id);
                    }
                }
                self.rule_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.rule_revision,
                    affected_ids: affected,
                }))
            }
            Request::FirewallList { .. } => Ok(Reply::Firewall(FirewallSnapshot {
                revision: self.firewall_revision,
                management_enabled: self.firewall_management_enabled,
                page: Page {
                    snapshot_id: "fw-1".into(),
                    as_of_ms: now_ms,
                    rows: self.firewall_rules.clone(),
                    next_cursor: None,
                },
            })),
            Request::FirewallUpsert { id, spec, expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                let state = if self.firewall_management_enabled {
                    SyncState::Applied
                } else {
                    SyncState::Pending
                };
                let affected_id = if let Some(existing_id) = id {
                    let row = self
                        .firewall_rules
                        .iter_mut()
                        .find(|r| r.id == existing_id)
                        .ok_or_else(|| api_err(ErrorCode::NotFound, "Firewall rule not found."))?;
                    row.actual = self.firewall_management_enabled.then(|| spec.clone());
                    row.desired = spec;
                    row.state = state;
                    row.last_error = None;
                    existing_id
                } else {
                    self.next_id += 1;
                    let new_id = self.next_id;
                    self.firewall_rules.push(FirewallRow {
                        id: new_id,
                        actual: self.firewall_management_enabled.then(|| spec.clone()),
                        desired: spec,
                        state,
                        last_error: None,
                    });
                    new_id
                };
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: vec![affected_id],
                }))
            }
            Request::FirewallDelete { ids, expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                self.firewall_rules.retain(|r| !ids.contains(&r.id));
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: ids,
                }))
            }
            Request::FirewallSetEnabled { ids, enabled, expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                for row in &mut self.firewall_rules {
                    if ids.contains(&row.id) {
                        row.desired.enabled = enabled;
                        row.state = if self.firewall_management_enabled {
                            SyncState::Applied
                        } else {
                            SyncState::Pending
                        };
                    }
                }
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: ids,
                }))
            }
            Request::FirewallSetManagement { enabled, expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                self.firewall_management_enabled = enabled;
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: vec![],
                }))
            }
            Request::FirewallDisableAll { expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                let ids: Vec<Id> = self.firewall_rules.iter().map(|r| r.id).collect();
                for row in &mut self.firewall_rules {
                    row.desired.enabled = false;
                }
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: ids,
                }))
            }
            Request::FirewallDeleteAll { expected_revision } => {
                if expected_revision != self.firewall_revision {
                    return Err(api_err(ErrorCode::Conflict, "Firewall revision mismatch."));
                }
                let ids: Vec<Id> = self.firewall_rules.iter().map(|r| r.id).collect();
                self.firewall_rules.clear();
                self.firewall_revision += 1;
                Ok(Reply::Mutation(Mutation {
                    revision: self.firewall_revision,
                    affected_ids: ids,
                }))
            }
            Request::DevicesList(q) => {
                let mut rows = self.devices.clone();
                if let Some(p) = q.presence {
                    rows.retain(|d| d.presence == p);
                }
                if !q.search.trim().is_empty() {
                    let kw = q.search.trim().to_ascii_lowercase();
                    rows.retain(|d| {
                        d.label.to_ascii_lowercase().contains(&kw)
                            || d.addresses
                                .iter()
                                .any(|a| a.ip.contains(&kw) || a.mac.to_ascii_lowercase().contains(&kw))
                    });
                }
                Ok(Reply::Devices(Page {
                    snapshot_id: "dev-1".into(),
                    as_of_ms: now_ms,
                    rows,
                    next_cursor: None,
                }))
            }
            Request::DevicesScan(scan) => {
                let valid_adapter = self.networks.iter().any(|n| {
                    n.id == scan.adapter_id
                        && n.connected
                        && matches!(n.identity, NetworkIdentity::Adapter { .. })
                });
                if !valid_adapter {
                    return Err(api_err(
                        ErrorCode::NotFound,
                        "Connected adapter not found",
                    ));
                }
                if let Some(cidr) = scan.ipv4_cidr.as_deref() {
                    if let Err(msg) = crate::pages_logic::validate_scan_ipv4_cidr(cidr) {
                        let code = if msg.contains("1024") {
                            ErrorCode::RangeTooLarge
                        } else {
                            ErrorCode::InvalidArgument
                        };
                        return Err(api_err(code, &msg));
                    }
                }
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::DeviceScan,
                        state: JobState::Running,
                        completed_units: 64,
                        total_units: Some(254),
                        artifact_id: None,
                        error: None,
                    },
                );
                // Add a discovered demo device if not already present
                if !self.devices.iter().any(|d| d.id == 303) {
                    self.devices.push(DeviceRow {
                        id: 303,
                        label: "Synology NAS".into(),
                        vendor: Some("Synology Inc.".into()),
                        watched: false,
                        presence: DevicePresence::Seen,
                        addresses: vec![DeviceAddress {
                            network_id: scan.adapter_id,
                            mac: "00:11:32:AA:BB:CC".into(),
                            ip: "192.168.50.88".into(),
                            last_seen_ms: now_ms,
                        }],
                        first_seen_ms: now_ms,
                        last_seen_ms: now_ms,
                    });
                }
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::DeviceScan,
                }))
            }
            Request::DevicesUpdate { id, label, watched } => {
                let dev = self
                    .devices
                    .iter_mut()
                    .find(|d| d.id == id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Device not found."))?;
                dev.label = label;
                dev.watched = watched;
                Ok(Reply::Ack)
            }
            Request::DevicesRemove { ids } => {
                self.devices.retain(|d| !ids.contains(&d.id));
                Ok(Reply::Ack)
            }
            Request::DevicesMerge { keep_id, remove_ids } => {
                if remove_ids.contains(&keep_id) || remove_ids.is_empty() {
                    return Err(api_err(ErrorCode::InvalidArgument, "Invalid merge target."));
                }
                let mut merged_addrs = Vec::new();
                for d in &self.devices {
                    if remove_ids.contains(&d.id) {
                        merged_addrs.extend(d.addresses.clone());
                    }
                }
                let keep = self
                    .devices
                    .iter_mut()
                    .find(|d| d.id == keep_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Keep device not found."))?;
                keep.addresses.extend(merged_addrs);
                self.devices.retain(|d| !remove_ids.contains(&d.id));
                Ok(Reply::Ack)
            }
            Request::NotificationsList(q) => {
                let unread_count = self.notifications.iter().filter(|n| !n.read).count() as u64;
                let mut rows = self.notifications.clone();
                if q.unread_only {
                    rows.retain(|n| !n.read);
                }
                if !q.kinds.is_empty() {
                    rows.retain(|n| q.kinds.contains(&n.kind));
                }
                Ok(Reply::Notifications(NotificationsSnapshot {
                    unread_count,
                    page: Page {
                        snapshot_id: "notif-1".into(),
                        as_of_ms: now_ms,
                        rows,
                        next_cursor: None,
                    },
                }))
            }
            Request::NotificationsMarkRead { selection, read } => {
                match selection {
                    NotificationSelection::Ids { ids } => {
                        for n in &mut self.notifications {
                            if ids.contains(&n.id) {
                                n.read = read;
                            }
                        }
                    }
                    NotificationSelection::Matching { kinds, before_ms } => {
                        for n in &mut self.notifications {
                            let kind_ok = kinds.is_empty() || kinds.contains(&n.kind);
                            if kind_ok && n.last_ms <= before_ms {
                                n.read = read;
                            }
                        }
                    }
                }
                Ok(Reply::Ack)
            }
            Request::NotificationsDismiss { selection } => {
                match selection {
                    NotificationSelection::Ids { ids } => {
                        self.notifications.retain(|n| !ids.contains(&n.id));
                    }
                    NotificationSelection::Matching { kinds, before_ms } => {
                        self.notifications.retain(|n| {
                            let kind_ok = kinds.is_empty() || kinds.contains(&n.kind);
                            !(kind_ok && n.last_ms <= before_ms)
                        });
                    }
                }
                Ok(Reply::Ack)
            }
            Request::SettingsGet => Ok(Reply::Settings(self.settings.clone())),
            Request::SettingsUpdate { section, expected_revision } => {
                if expected_revision != self.settings_revision {
                    return Err(api_err(ErrorCode::Conflict, "Settings revision mismatch."));
                }
                match section {
                    SettingsSection::Collection(v) => self.settings.collection = v,
                    SettingsSection::Storage(v) => self.settings.storage = v,
                    SettingsSection::Limits(v) => self.settings.limits = v,
                    SettingsSection::Discovery(v) => self.settings.discovery = v,
                    SettingsSection::Notifications(v) => self.settings.notifications = v,
                }
                self.settings_revision += 1;
                self.settings.revision = self.settings_revision;
                Ok(Reply::Settings(self.settings.clone()))
            }
            Request::SettingsReset { domain, expected_revision } => {
                if expected_revision != self.settings_revision {
                    return Err(api_err(ErrorCode::Conflict, "Settings revision mismatch."));
                }
                match domain {
                    SettingsDomain::Collection => self.settings.collection = Default::default(),
                    SettingsDomain::Storage => self.settings.storage = Default::default(),
                    SettingsDomain::Limits => self.settings.limits = Default::default(),
                    SettingsDomain::Discovery => self.settings.discovery = Default::default(),
                    SettingsDomain::Notifications => self.settings.notifications = Default::default(),
                    SettingsDomain::All => {
                        self.settings.collection = Default::default();
                        self.settings.storage = Default::default();
                        self.settings.limits = Default::default();
                        self.settings.discovery = Default::default();
                        self.settings.notifications = Default::default();
                    }
                }
                self.settings_revision += 1;
                self.settings.revision = self.settings_revision;
                Ok(Reply::Settings(self.settings.clone()))
            }
            Request::SettingsRetryStorage => {
                Ok(Reply::Ack)
            }
            Request::SrumImport => {
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                self.srum_status = SrumStatus {
                    state: JobState::Succeeded,
                    job_id: Some(job_id),
                    last_run_ms: Some(now_ms),
                    imported_range: Some(TimeRange {
                        start_ms: now_ms - 86_400_000 * 30,
                        end_ms: now_ms - 86_400_000 * 7,
                    }),
                    cutoff_ms: Some(now_ms - 86_400_000 * 7),
                    imported_rows: self.srum_status.imported_rows + 15,
                    skipped_rows: self.srum_status.skipped_rows + 2,
                    error: None,
                };
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::SrumImport,
                        state: JobState::Succeeded,
                        completed_units: 100,
                        total_units: Some(100),
                        artifact_id: None,
                        error: None,
                    },
                );
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::SrumImport,
                }))
            }
            Request::SrumStatus => Ok(Reply::Srum(self.srum_status.clone())),
            Request::JobsGet { job_id } => {
                let status = self
                    .jobs
                    .get_mut(&job_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Job not found."))?;
                // Advance simulated Running jobs to Succeeded on poll
                if status.state == JobState::Running {
                    status.state = JobState::Succeeded;
                    status.completed_units = status.total_units.unwrap_or(100);
                }
                Ok(Reply::JobStatus(status.clone()))
            }
            Request::JobsCancel { job_id } => {
                let status = self
                    .jobs
                    .get_mut(&job_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Job not found."))?;
                if matches!(status.state, JobState::Queued | JobState::Running) {
                    status.state = JobState::Cancelled;
                }
                Ok(Reply::Ack)
            }
            Request::DiagnosticsSnapshot => {
                let etw_lost = if self.simulate_etw_loss { 42 } else { 0 };
                let q_drop = if self.simulate_etw_loss { 7 } else { 0 };
                Ok(Reply::Diagnostics(Diagnostics {
                    now_ms,
                    service_epoch: "mock-epoch-1".into(),
                    uptime_ms: 1_800_000,
                    components: vec![
                        ComponentStatus {
                            name: "etw".into(),
                            state: ComponentState::Running,
                            last_error: None,
                        },
                        ComponentStatus {
                            name: "interfaces".into(),
                            state: ComponentState::Running,
                            last_error: None,
                        },
                        ComponentStatus {
                            name: "dns".into(),
                            state: ComponentState::Unavailable,
                            last_error: Some("本机 DNS Client 事件无 TTL 证据，改用后台限速 PTR".into()),
                        },
                    ],
                    etw_events_per_sec: 1842.0,
                    etw_events_lost: etw_lost,
                    etw_realtime_buffers_lost: if self.simulate_etw_loss { 1 } else { 0 },
                    etw_log_buffers_lost: 0,
                    user_queue_dropped_events: q_drop,
                    dropped_events: etw_lost + q_drop,
                    decode_errors: 0,
                    queue_depth: 12,
                    queue_high_water: 180,
                    max_consumer_lag_ms: 4,
                    etw_buffer_count: 64,
                    etw_free_buffers: 62,
                    sample_interval_ms: self.settings.collection.sample_interval_ms,
                    ring_points: 1800,
                    nominal_ring_capacity: 3600,
                    retained_from_ms: Some(now_ms - 1_800_000),
                    ring_bytes: 1_450_000,
                    ring_evictions: 0,
                    subscriber_count: 1,
                    ipc_dropped_frames: 0,
                    storage_pending_bytes: 0,
                    last_commit_ms: Some(now_ms - 3_000),
                    wal_bytes: 524_288,
                    storage_gaps: vec![],
                }))
            }
            Request::DiagnosticsExport => {
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                let artifact_id = format!("art-diag-{job_id}");
                self.artifacts.insert(
                    artifact_id.clone(),
                    MockArtifact {
                        name: "netfacet-diagnostics.json".into(),
                        bytes: br#"{"service":"netfacet-mock","etw_events_per_sec":1842}"#.to_vec(),
                    },
                );
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::DiagnosticsExport,
                        state: JobState::Succeeded,
                        completed_units: 1,
                        total_units: Some(1),
                        artifact_id: Some(artifact_id),
                        error: None,
                    },
                );
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::DiagnosticsExport,
                }))
            }
            Request::StorageBackup => {
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                let artifact_id = format!("art-backup-{job_id}");
                self.artifacts.insert(
                    artifact_id.clone(),
                    MockArtifact {
                        name: "netfacet-backup.db".into(),
                        bytes: b"SQLite format 3\0mock-netfacet-backup".to_vec(),
                    },
                );
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::Backup,
                        state: JobState::Succeeded,
                        completed_units: 1,
                        total_units: Some(1),
                        artifact_id: Some(artifact_id),
                        error: None,
                    },
                );
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::Backup,
                }))
            }
            Request::StorageRestoreBegin { size_bytes } => {
                self.next_id += 1;
                let upload_id = format!("up-{}", self.next_id);
                self.uploads.insert(
                    upload_id.clone(),
                    MockUpload {
                        expected_size: size_bytes,
                        bytes: Vec::with_capacity(size_bytes.min(1024 * 1024) as usize),
                    },
                );
                Ok(Reply::Upload(UploadProgress {
                    upload_id,
                    next_offset: 0,
                }))
            }
            Request::StorageRestoreWrite {
                upload_id,
                offset,
                data,
            } => {
                let up = self
                    .uploads
                    .get_mut(&upload_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Upload not found."))?;
                if offset != up.bytes.len() as u64 {
                    return Err(api_err(ErrorCode::InvalidArgument, "Upload offset mismatch."));
                }
                up.bytes.extend_from_slice(&data);
                Ok(Reply::Upload(UploadProgress {
                    upload_id,
                    next_offset: up.bytes.len() as u64,
                }))
            }
            Request::StorageRestoreCommit { upload_id } => {
                let up = self
                    .uploads
                    .remove(&upload_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Upload not found."))?;
                if up.bytes.len() as u64 != up.expected_size {
                    return Err(api_err(
                        ErrorCode::InvalidArgument,
                        "Uploaded byte count does not match declared size.",
                    ));
                }
                let job_id = self.next_job_id;
                self.next_job_id += 1;
                self.jobs.insert(
                    job_id,
                    JobStatus {
                        job_id,
                        kind: JobKind::Restore,
                        state: JobState::Succeeded,
                        completed_units: 1,
                        total_units: Some(1),
                        artifact_id: None,
                        error: None,
                    },
                );
                Ok(Reply::Job(JobAccepted {
                    job_id,
                    kind: JobKind::Restore,
                }))
            }
            Request::ArtifactsRead {
                artifact_id,
                offset,
                max_bytes,
            } => {
                let art = self
                    .artifacts
                    .get(&artifact_id)
                    .ok_or_else(|| api_err(ErrorCode::NotFound, "Artifact not found."))?;
                let total = art.bytes.len() as u64;
                let start = (offset as usize).min(art.bytes.len());
                let take = (max_bytes as usize).min(MAX_ARTIFACT_CHUNK_BYTES as usize);
                let end = (start + take).min(art.bytes.len());
                let eof = end >= art.bytes.len();
                Ok(Reply::Artifact(ArtifactChunk {
                    artifact_id,
                    name: art.name.clone(),
                    total_bytes: total,
                    offset,
                    data: art.bytes[start..end].to_vec(),
                    eof,
                }))
            }
            Request::ArtifactsRelease { artifact_id } => {
                self.artifacts.remove(&artifact_id);
                Ok(Reply::Ack)
            }
            Request::ConnectionRoute {
                connection_id,
                service_epoch,
            } => {
                if service_epoch != "mock-epoch-1" {
                    return Err(api_err(
                        ErrorCode::QueryExpired,
                        "Service epoch changed; refresh live connections before tracing.",
                    ));
                }
                let Some(row) = self
                    .connections
                    .iter()
                    .find(|c| c.connection_id == connection_id)
                else {
                    return Err(api_err(
                        ErrorCode::SourceUnavailable,
                        "Connection snapshot expired or connection closed.",
                    ));
                };
                let is_loopback = |ip: &str| ip == "127.0.0.1" || ip == "::1";
                let local_proxy = if row.transport == Transport::Tcp
                    && is_loopback(&row.local.address)
                    && is_loopback(&row.remote.address)
                {
                    let peer = self.connections.iter().find(|other| {
                        other.connection_id != row.connection_id
                            && other.transport == Transport::Tcp
                            && other.local == row.remote
                            && other.remote == row.local
                    });
                    if let Some(peer) = peer {
                        let row_is_proxy = row
                            .app_id
                            .and_then(|id| self.apps.iter().find(|a| a.id == id))
                            .is_some_and(|a| self.effective_flags(a).0.is_proxy_core);
                        let peer_is_proxy = peer
                            .app_id
                            .and_then(|id| self.apps.iter().find(|a| a.id == id))
                            .is_some_and(|a| self.effective_flags(a).0.is_proxy_core);
                        if row_is_proxy != peer_is_proxy {
                            let (client_row, proxy_row) = if peer_is_proxy {
                                (row, peer)
                            } else {
                                (peer, row)
                            };
                            match (client_row.process.clone(), proxy_row.process.clone()) {
                                (Some(client_process), Some(proxy_process)) => Some(LocalProxyHop {
                                    client: client_row.local.clone(),
                                    proxy: proxy_row.local.clone(),
                                    client_process,
                                    proxy_process,
                                    client_app_id: client_row.app_id,
                                    proxy_app_id: proxy_row.app_id,
                                }),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    } else {
                        self.ports
                            .iter()
                            .find(|p| {
                                p.kind == PortKind::TcpListen
                                    && p.local.port == row.remote.port
                                    && p.app_id
                                        .and_then(|id| self.apps.iter().find(|a| a.id == id))
                                        .is_some_and(|a| self.effective_flags(a).0.is_proxy_core)
                            })
                            .and_then(|proxy_port| {
                                Some(LocalProxyHop {
                                    client: row.local.clone(),
                                    proxy: row.remote.clone(),
                                    client_process: row.process.clone()?,
                                    proxy_process: proxy_port.process.clone()?,
                                    client_app_id: row.app_id,
                                    proxy_app_id: proxy_port.app_id,
                                })
                            })
                    }
                } else {
                    None
                };
                let status = if local_proxy.is_some() {
                    ConnectionRouteStatus::ConfirmedLocalProxy
                } else {
                    ConnectionRouteStatus::Unverified
                };
                let mut network_path = Vec::new();
                let is_any_loopback =
                    is_loopback(&row.local.address) || is_loopback(&row.remote.address);
                if let Some(net) = self.networks.iter().find(|n| n.connected) {
                    let adapter_class = match &net.identity {
                        NetworkIdentity::Adapter { class, .. } => Some(*class),
                        NetworkIdentity::Profile { .. } => Some(AdapterClass::Physical),
                    };
                    network_path.push(NetworkPathEvidence {
                        source: NetworkPathSource::ObservedSourceInterface,
                        as_of_ms: now_ms,
                        source_address: row.local.address.clone(),
                        destination_address: row.remote.address.clone(),
                        adapter_id: Some(net.id),
                        profile_id: None,
                        interface_index: Some(net.id as u32),
                        interface_name: Some(net.name.clone()),
                        adapter_class,
                        profile_name: Some("办公网络".into()),
                        next_hop: None,
                    });
                    if !is_any_loopback {
                        network_path.push(NetworkPathEvidence {
                            source: NetworkPathSource::SystemRoute,
                            as_of_ms: now_ms,
                            source_address: row.local.address.clone(),
                            destination_address: row.remote.address.clone(),
                            adapter_id: Some(net.id),
                            profile_id: None,
                            interface_index: Some(net.id as u32),
                            interface_name: Some(net.name.clone()),
                            adapter_class,
                            profile_name: Some("办公网络".into()),
                            next_hop: Some("192.168.1.1".into()),
                        });
                    }
                }
                Ok(Reply::ConnectionRoute(ConnectionRoute {
                    connection_id,
                    as_of_ms: now_ms,
                    status,
                    local_proxy,
                    network_path,
                }))
            }
        }
    }
}

fn slice_history(result: &mut HistoryResult, offset: usize, limit: u16) -> Result<(), ApiError> {
    let limit = usize::from(limit);
    let rows = &result.page.rows;
    if offset > rows.len() || !offset.is_multiple_of(limit) {
        return Err(api_err(ErrorCode::InvalidArgument, "Invalid history offset."));
    }
    let end = (offset + limit).min(rows.len());
    result.page.next_cursor = (end < rows.len()).then(|| format!("{}:{end}", result.query_id));
    result.page.rows = rows[offset..end].to_vec();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(mock: &mut MockBackend, request: Request) -> Outcome {
        match mock.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 1,
            request,
        }) {
            ServerMessage::Response { outcome, .. } => outcome,
            other => panic!("expected response, got {other:?}"),
        }
    }

    #[test]
    fn mock_enforces_non_admin_permission_denied() {
        let mut mock = MockBackend::new(false);
        let out = send(
            &mut mock,
            Request::FirewallSetManagement {
                enabled: false,
                expected_revision: 1,
            },
        );
        assert!(matches!(
            out,
            Outcome::Error(ApiError {
                code: ErrorCode::PermissionDenied,
                ..
            })
        ));
    }

    #[test]
    fn mock_rejects_virtual_adapter_in_physical_scope_and_stale_rule_revision() {
        let mut mock = MockBackend::new(true);
        let bad_net = send(
            &mut mock,
            Request::LiveSubscribe(LiveSubscribe {
                traffic: TrafficFilter {
                    scope: Scope::Physical,
                    networks: NetworkSelection::Selected {
                        ids: vec![13], // Mihomo TUN (virtual!)
                        include_unknown: false,
                    },
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                window_seconds: 60,
                include_per_app: false,
                include_per_network: false,
                overlay_proxy: false,
            }),
        );
        assert!(matches!(
            bad_net,
            Outcome::Error(ApiError {
                code: ErrorCode::InvalidNetworkForScope,
                ..
            })
        ));

        let stale = send(
            &mut mock,
            Request::RulesPatchApps {
                app_ids: vec![1],
                patch: RulePatch {
                    hide_from_ranking: Some(true),
                    ..Default::default()
                },
                expected_revision: 999,
            },
        );
        assert!(matches!(
            stale,
            Outcome::Error(ApiError {
                code: ErrorCode::Conflict,
                ..
            })
        ));
    }

    #[test]
    fn mock_separates_srum_coarse_and_dropped_events_diagnostics() {
        let mut mock = MockBackend::new(true);
        mock.simulate_etw_loss = true;
        let diag = send(&mut mock, Request::DiagnosticsSnapshot);
        match diag {
            Outcome::Ok(Reply::Diagnostics(d)) => {
                assert_eq!(d.etw_events_lost, 42);
                assert_eq!(d.user_queue_dropped_events, 7);
                assert_eq!(d.dropped_events, 49);
                // realtime_buffers_lost is NOT added to dropped_events!
                assert_eq!(d.etw_realtime_buffers_lost, 1);
            }
            other => panic!("unexpected diagnostics: {other:?}"),
        }

        let srum_on_phys = send(
            &mut mock,
            Request::HistoryQuery(HistoryQuery {
                traffic: TrafficFilter {
                    scope: Scope::Physical,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                range: TimeRange {
                    start_ms: 1_796_000_000_000,
                    end_ms: 1_796_890_000_000,
                },
                daily_hours: None,
                source: DataSource::CapturedWithSrumBeforeInstall,
                view: HistoryView::Trend,
                grain: Grain::Auto,
                group_by: GroupBy::Interface,
                week_start: WeekStart::Monday,
                top_n: None,
                sort: vec![],
                page: PageRequest {
                    limit: 50,
                    cursor: None,
                },
            }),
        );
        assert!(matches!(
            srum_on_phys,
            Outcome::Error(ApiError {
                code: ErrorCode::UnsupportedSourceForScope,
                ..
            })
        ));
    }
}
