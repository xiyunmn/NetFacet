PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA cache_size = -2048;
PRAGMA temp_store = FILE;
PRAGMA mmap_size = 0;
PRAGMA busy_timeout = 2000;
PRAGMA wal_autocheckpoint = 0;

CREATE TABLE apps (
    id INTEGER PRIMARY KEY,
    identity_key TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    exe_path TEXT,
    path_key TEXT,
    exe_key TEXT,
    msix_key TEXT,
    app_kind TEXT NOT NULL CHECK(app_kind IN ('desktop','store','service','background','unknown')),
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX apps_path ON apps(path_key);
CREATE INDEX apps_msix ON apps(msix_key);
CREATE INDEX apps_exe ON apps(exe_key);

CREATE TABLE processes (
    pid INTEGER NOT NULL,
    start_time_utc INTEGER NOT NULL,
    app_id INTEGER REFERENCES apps(id),
    user_sid TEXT,
    session_id INTEGER,
    exe_path TEXT,
    end_ms INTEGER,
    PRIMARY KEY(pid, start_time_utc)
) STRICT;
CREATE INDEX processes_app ON processes(app_id, start_time_utc);

CREATE TABLE app_rules (
    id INTEGER PRIMARY KEY,
    match_kind TEXT NOT NULL CHECK(match_kind IN ('path','msix','exe')),
    match_key TEXT NOT NULL,
    display_value TEXT NOT NULL,
    hide_from_ranking INTEGER NOT NULL CHECK(hide_from_ranking IN (0,1)),
    exclude_from_app_total INTEGER NOT NULL CHECK(exclude_from_app_total IN (0,1)),
    is_proxy_core INTEGER NOT NULL CHECK(is_proxy_core IN (0,1)),
    disable_app_capture INTEGER NOT NULL CHECK(disable_app_capture IN (0,1)),
    updated_ms INTEGER NOT NULL,
    UNIQUE(match_kind, match_key)
) STRICT;

CREATE TABLE networks (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('profile','adapter')),
    stable_key TEXT NOT NULL,
    name TEXT NOT NULL,
    ssid BLOB,
    adapter_class TEXT CHECK(adapter_class IN ('physical','virtual','loopback','filter','unknown')),
    if_type INTEGER,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    removed_ms INTEGER,
    UNIQUE(kind, stable_key),
    CHECK((kind='profile' AND adapter_class IS NULL) OR
          (kind='adapter' AND adapter_class IS NOT NULL))
) STRICT;
CREATE TABLE network_bindings (
    adapter_id INTEGER NOT NULL REFERENCES networks(id),
    profile_id INTEGER NOT NULL REFERENCES networks(id),
    start_ms INTEGER NOT NULL,
    end_ms INTEGER,
    PRIMARY KEY(adapter_id, profile_id, start_ms)
) STRICT;
CREATE INDEX bindings_profile ON network_bindings(profile_id, start_ms);

CREATE TABLE history_hours (
    start_ms INTEGER PRIMARY KEY,
    end_ms INTEGER NOT NULL,
    local_date TEXT NOT NULL,
    local_hour INTEGER NOT NULL CHECK(local_hour BETWEEN 0 AND 23),
    utc_offset_minutes INTEGER NOT NULL,
    CHECK(end_ms > start_ms)
) STRICT;
CREATE INDEX hours_local_date ON history_hours(local_date, start_ms);

CREATE TABLE usage_hourly (
    id INTEGER PRIMARY KEY,
    hour_ms INTEGER NOT NULL REFERENCES history_hours(start_ms),
    source TEXT NOT NULL CHECK(source IN ('captured','srum')),
    scope TEXT NOT NULL CHECK(scope IN ('app','physical','proxy','lan','virtual','unattributed')),
    app_id INTEGER REFERENCES apps(id),
    adapter_id INTEGER REFERENCES networks(id),
    profile_id INTEGER REFERENCES networks(id),
    reason TEXT NOT NULL CHECK(reason IN ('none','process_unknown','identity_unknown',
        'proxy_egress_unmapped','local_endpoint_unresolved','capture_disabled')),
    rx_bytes INTEGER NOT NULL CHECK(rx_bytes >= 0),
    tx_bytes INTEGER NOT NULL CHECK(tx_bytes >= 0),
    quality_flags INTEGER NOT NULL DEFAULT 0,
    CHECK(scope NOT IN ('physical','virtual','unattributed') OR app_id IS NULL),
    CHECK((scope='unattributed' AND reason<>'none') OR
          (scope<>'unattributed' AND reason='none')),
    CHECK(source<>'srum' OR scope='app')
) STRICT;
CREATE UNIQUE INDEX usage_key ON usage_hourly(
    hour_ms, source, scope, COALESCE(app_id,0), COALESCE(adapter_id,0),
    COALESCE(profile_id,0), reason
);
CREATE INDEX usage_scope_time ON usage_hourly(scope, source, hour_ms);
CREATE INDEX usage_app_time ON usage_hourly(app_id, scope, hour_ms);
CREATE INDEX usage_adapter_time ON usage_hourly(adapter_id, scope, hour_ms);
CREATE INDEX usage_profile_time ON usage_hourly(profile_id, scope, hour_ms);

CREATE TABLE capture_coverage (
    id INTEGER PRIMARY KEY,
    source TEXT NOT NULL CHECK(source IN ('etw','interface')),
    adapter_id INTEGER REFERENCES networks(id),
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('complete','partial','disabled','failed')),
    quality_flags INTEGER NOT NULL DEFAULT 0,
    CHECK(end_ms > start_ms)
) STRICT;
CREATE INDEX coverage_time ON capture_coverage(source, start_ms, end_ms);

CREATE TABLE hosts_hourly (
    id INTEGER PRIMARY KEY,
    hour_ms INTEGER NOT NULL REFERENCES history_hours(start_ms),
    app_id INTEGER REFERENCES apps(id),
    adapter_id INTEGER REFERENCES networks(id),
    profile_id INTEGER REFERENCES networks(id),
    scope TEXT NOT NULL CHECK(scope IN ('app','proxy','lan','unattributed')),
    host_key TEXT NOT NULL,
    remote_ip TEXT NOT NULL,
    name_evidence TEXT NOT NULL CHECK(name_evidence IN ('ip','dns','ptr')),
    rx_bytes INTEGER NOT NULL CHECK(rx_bytes >= 0),
    tx_bytes INTEGER NOT NULL CHECK(tx_bytes >= 0),
    first_ms INTEGER NOT NULL,
    last_ms INTEGER NOT NULL,
    quality_flags INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX hosts_hour_key ON hosts_hourly(
    hour_ms, COALESCE(app_id,0), COALESCE(adapter_id,0), COALESCE(profile_id,0),
    scope, host_key, remote_ip, name_evidence
);
CREATE INDEX hosts_hour_app ON hosts_hourly(app_id, hour_ms);

CREATE TABLE hosts_daily (
    id INTEGER PRIMARY KEY,
    local_date TEXT NOT NULL,
    app_id INTEGER REFERENCES apps(id),
    adapter_id INTEGER REFERENCES networks(id),
    profile_id INTEGER REFERENCES networks(id),
    scope TEXT NOT NULL CHECK(scope IN ('app','proxy','lan','unattributed')),
    host_key TEXT NOT NULL,
    remote_ip TEXT NOT NULL,
    name_evidence TEXT NOT NULL CHECK(name_evidence IN ('ip','dns','ptr')),
    rx_bytes INTEGER NOT NULL CHECK(rx_bytes >= 0),
    tx_bytes INTEGER NOT NULL CHECK(tx_bytes >= 0),
    first_ms INTEGER NOT NULL,
    last_ms INTEGER NOT NULL,
    quality_flags INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX hosts_day_key ON hosts_daily(
    local_date, COALESCE(app_id,0), COALESCE(adapter_id,0), COALESCE(profile_id,0),
    scope, host_key, remote_ip, name_evidence
);
CREATE INDEX hosts_day_app ON hosts_daily(app_id, local_date);

CREATE TABLE dns_cache (
    ip TEXT NOT NULL,
    name TEXT NOT NULL,
    owner_key TEXT NOT NULL,
    adapter_key TEXT NOT NULL,
    observed_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    evidence TEXT NOT NULL CHECK(evidence IN ('dns','ptr')),
    PRIMARY KEY(ip, name, owner_key, adapter_key)
) STRICT;
CREATE INDEX dns_expiry ON dns_cache(expires_ms);

CREATE TABLE devices (
    id INTEGER PRIMARY KEY,
    label TEXT NOT NULL,
    vendor TEXT,
    is_watched INTEGER NOT NULL DEFAULT 0 CHECK(is_watched IN (0,1)),
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE device_addresses (
    network_id INTEGER NOT NULL REFERENCES networks(id),
    mac TEXT NOT NULL,
    ip TEXT NOT NULL,
    device_id INTEGER NOT NULL REFERENCES devices(id),
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    PRIMARY KEY(network_id, mac, ip)
) STRICT;
CREATE INDEX device_addresses_device ON device_addresses(device_id);

CREATE TABLE notifications (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('limit_warning','limit_exceeded','new_app',
        'proxy_suggestion','device_seen','device_missing','collection_issue')),
    dedupe_key TEXT NOT NULL UNIQUE,
    first_ms INTEGER NOT NULL,
    last_ms INTEGER NOT NULL,
    occurrences INTEGER NOT NULL DEFAULT 1,
    level TEXT NOT NULL CHECK(level IN ('info','warning','error')),
    payload_json TEXT NOT NULL,
    read_ms INTEGER,
    dismissed_ms INTEGER
) STRICT;
CREATE INDEX notifications_latest ON notifications(last_ms DESC, id DESC);
CREATE INDEX notifications_unread ON notifications(last_ms DESC) WHERE read_ms IS NULL AND dismissed_ms IS NULL;

CREATE TABLE firewall_rules (
    id INTEGER PRIMARY KEY,
    os_name TEXT NOT NULL UNIQUE,
    spec_json TEXT NOT NULL,
    desired_enabled INTEGER NOT NULL CHECK(desired_enabled IN (0,1)),
    operation TEXT NOT NULL CHECK(operation IN ('upsert','set_enabled','delete')),
    sync_state TEXT NOT NULL CHECK(sync_state IN ('pending','applied','failed','drifted')),
    last_error TEXT,
    updated_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE settings (
    domain TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    value_json TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE srum_state (
    id INTEGER PRIMARY KEY CHECK(id=1),
    state TEXT NOT NULL CHECK(state IN ('idle','running','succeeded','failed','cancelled')),
    generation_key TEXT,
    last_auto_id INTEGER,
    last_run_ms INTEGER,
    imported_from_ms INTEGER,
    imported_to_ms INTEGER,
    cutoff_ms INTEGER,
    imported_rows INTEGER NOT NULL DEFAULT 0,
    error TEXT
) STRICT;
CREATE TABLE srum_records (
    generation_key TEXT NOT NULL,
    auto_id INTEGER NOT NULL,
    record_ms INTEGER NOT NULL,
    hour_ms INTEGER NOT NULL REFERENCES history_hours(start_ms),
    app_id INTEGER REFERENCES apps(id),
    adapter_id INTEGER REFERENCES networks(id),
    profile_id INTEGER REFERENCES networks(id),
    rx_bytes INTEGER NOT NULL CHECK(rx_bytes >= 0),
    tx_bytes INTEGER NOT NULL CHECK(tx_bytes >= 0),
    PRIMARY KEY(generation_key, auto_id)
) STRICT;

-- schema 2: process evidence begins here; older app totals are never backfilled.
CREATE TABLE device_network_scans (
    network_id INTEGER PRIMARY KEY REFERENCES networks(id),
    connected INTEGER NOT NULL CHECK(connected IN(0,1)),
    last_success_ms INTEGER,
    last_scan_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE detail_meta (
    id INTEGER PRIMARY KEY CHECK(id=1),
    process_capture_from_ms INTEGER NOT NULL
) STRICT;
INSERT INTO detail_meta VALUES(1,0);
CREATE TABLE process_usage_hourly (
    id INTEGER PRIMARY KEY,
    hour_ms INTEGER NOT NULL REFERENCES history_hours(start_ms),
    scope TEXT NOT NULL CHECK(scope IN ('app','proxy','lan','unattributed')),
    app_id INTEGER REFERENCES apps(id),
    adapter_id INTEGER REFERENCES networks(id),
    profile_id INTEGER REFERENCES networks(id),
    reason TEXT NOT NULL CHECK(reason IN ('none','process_unknown','identity_unknown',
        'proxy_egress_unmapped','local_endpoint_unresolved','capture_disabled')),
    pid INTEGER NOT NULL CHECK(pid>=0 AND pid<=4294967295),
    start_time_utc INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL CHECK(rx_bytes>=0),
    tx_bytes INTEGER NOT NULL CHECK(tx_bytes>=0),
    quality_flags INTEGER NOT NULL DEFAULT 0,
    CHECK(reason<>'capture_disabled')
) STRICT;
CREATE UNIQUE INDEX process_usage_key ON process_usage_hourly(
    hour_ms,scope,COALESCE(app_id,0),COALESCE(adapter_id,0),COALESCE(profile_id,0),
    reason,pid,start_time_utc
);
CREATE INDEX process_usage_process ON process_usage_hourly(pid,start_time_utc,hour_ms);
CREATE INDEX process_usage_app ON process_usage_hourly(app_id,scope,hour_ms);
PRAGMA user_version = 2;
