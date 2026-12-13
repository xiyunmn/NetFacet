use std::{
    fs::File,
    io::Read,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Component, Path, Prefix},
};

use serde::Deserialize;

use super::ControllerEndpoint;

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn detect(path: &Path) -> Option<ControllerEndpoint> {
    let file = open_local_config(path)?;
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return parse_json(&read_bounded(file)?);
    }
    parse(file)
}

pub(super) fn parse(input: impl Read) -> Option<ControllerEndpoint> {
    let bytes = read_bounded(input)?;
    let settings: ControllerSettings = serde_yaml_ng::from_slice(&bytes).ok()?;
    settings.endpoint()
}

fn open_local_config(path: &Path) -> Option<File> {
    if !local_disk_path(path) {
        return None;
    }
    let path = path.canonicalize().ok()?;
    if !local_disk_path(&path) {
        return None;
    }
    let metadata = path.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return None;
    }
    File::open(path).ok()
}

#[derive(Deserialize)]
struct FlutterPreferences {
    #[serde(rename = "flutter.config")]
    config: Option<String>,
}

#[derive(Deserialize)]
struct FlClashConfig {
    #[serde(rename = "patchClashConfig")]
    patch: Option<ControllerSettings>,
}

/// FlClash keeps the live controller overrides in Flutter preferences; YAML can lag behind.
pub(super) fn detect_flclash(root: &Path) -> Option<ControllerEndpoint> {
    let preferences = root.join("shared_preferences.json");
    if preferences.exists() {
        let bytes = read_bounded(open_local_config(&preferences)?)?;
        let stored: FlutterPreferences = serde_json::from_slice(&bytes).ok()?;
        if let Some(config) = stored.config {
            let config: FlClashConfig = serde_json::from_str(&config).ok()?;
            // The live config's default is disabled, including when it has no patch.
            return config.patch?.endpoint();
        }
    }
    detect(&root.join("config.yaml"))
}

fn local_disk_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ControllerSettings {
    external_controller: Option<String>,
    external_controller_pipe: Option<String>,
    secret: Option<String>,
}

#[derive(Deserialize)]
struct SingBoxController {
    external_controller: Option<String>,
    secret: Option<String>,
}

fn parse_json(bytes: &[u8]) -> Option<ControllerEndpoint> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut config: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if !config.is_object() {
        return None;
    }
    if let Some(clash_api) = config.pointer_mut("/experimental/clash_api") {
        // An explicit sing-box section owns its setting, including an empty controller.
        if !clash_api.is_object() {
            return None;
        }
        let settings: SingBoxController = serde_json::from_value(clash_api.take()).ok()?;
        return http_endpoint(settings.external_controller?, settings.secret);
    }
    let settings: ControllerSettings = serde_json::from_value(config).ok()?;
    settings.endpoint()
}

fn read_bounded(input: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return None;
    }
    Some(bytes)
}

impl ControllerSettings {
    fn endpoint(self) -> Option<ControllerEndpoint> {
        if let Some(path) = self
            .external_controller_pipe
            .filter(|path| !path.is_empty())
        {
            // Native Clash-compatible HTTP pipes use OS permissions. The YAML
            // secret applies to the TCP controller.
            return ControllerEndpoint::from_named_pipe(path, None).ok();
        }
        http_endpoint(self.external_controller?, self.secret)
    }
}

fn http_endpoint(address: String, secret: Option<String>) -> Option<ControllerEndpoint> {
    ControllerEndpoint::new(local_http_address(&address)?, secret).ok()
}

fn local_http_address(address: &str) -> Option<SocketAddr> {
    if let Ok(address) = address.parse::<SocketAddr>() {
        if matches!(address, SocketAddr::V6(addr) if addr.scope_id() != 0) {
            return None;
        }
        // A wildcard listener accepts the corresponding loopback address.
        return Some(match address.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => (Ipv4Addr::LOCALHOST, address.port()).into(),
            IpAddr::V6(ip) if ip.is_unspecified() => {
                (std::net::Ipv6Addr::LOCALHOST, address.port()).into()
            }
            _ => address,
        });
    }
    let (host, port) = address.rsplit_once(':')?;
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return Some((Ipv4Addr::LOCALHOST, port.parse::<u16>().ok()?).into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_trace::ControllerAddress;

    #[test]
    fn detects_sing_box_json_with_an_explicit_local_controller() {
        for (listener, expected) in [
            ("127.0.0.1:9090", "127.0.0.1:9090"),
            ("0.0.0.0:9090", "127.0.0.1:9090"),
            (":9090", "127.0.0.1:9090"),
            ("LOCALHOST:9090", "127.0.0.1:9090"),
            ("[::]:9090", "[::1]:9090"),
        ] {
            let json = serde_json::json!({
                "inbounds": [{"type": "mixed", "listen_port": 7890}],
                "experimental": {
                    "cache_file": {"enabled": true},
                    "clash_api": {"external_controller": listener, "secret": "fixture-secret"}
                }
            });
            let endpoint = parse_json(&serde_json::to_vec(&json).unwrap()).unwrap();
            assert!(
                matches!(endpoint.address, ControllerAddress::Tcp(addr) if addr == expected.parse().unwrap())
            );
            assert_eq!(endpoint.secret.as_deref(), Some("fixture-secret"));
            assert!(!format!("{endpoint:?}").contains("fixture-secret"));
        }
        let json = br#"{"experimental":{"clash_api":{"external_controller":"127.0.0.1:9090"}}}"#;
        assert!(parse_json(json).unwrap().secret.is_none());
    }

    #[test]
    fn ignores_disabled_and_invalid_sing_box_listeners() {
        assert!(parse_json(br#"{"experimental":{"cache_file":{"enabled":true}}}"#).is_none());
        for settings in [
            serde_json::Value::Null,
            serde_json::json!({}),
            serde_json::json!({"secret": "fixture-secret"}),
            serde_json::json!({"external_controller": ""}),
            serde_json::json!({"external_controller": "127.0.0.1:0"}),
            serde_json::json!({"external_controller": "192.0.2.70:9090"}),
            serde_json::json!({"external_controller": "https://localhost:9090"}),
            serde_json::json!({"external_controller": "[::1%3]:9090"}),
            serde_json::json!({"external_controller": "[::%3]:9090"}),
            serde_json::json!({"external_controller": "127.0.0.1:9090", "secret": "x\r\ny"}),
            serde_json::json!(["127.0.0.1:9090", "fixture-secret"]),
        ] {
            let json = serde_json::json!({
                "experimental": {"clash_api": settings},
                "external-controller": "127.0.0.1:9999"
            });
            assert!(parse_json(&serde_json::to_vec(&json).unwrap()).is_none());
        }
    }

    #[test]
    fn flutter_overrides_take_precedence_including_explicit_disable() {
        let root = std::env::temp_dir().join(format!(
            "netfacet-controller-prefs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let yaml = root.join("config.yaml");
        let prefs = root.join("shared_preferences.json");
        std::fs::write(
            &yaml,
            "external-controller: 127.0.0.1:9091\nsecret: older-fixture\n",
        )
        .unwrap();
        let write_patch = |patch: serde_json::Value| {
            let config = serde_json::json!({"patchClashConfig": patch}).to_string();
            std::fs::write(
                &prefs,
                serde_json::json!({"flutter.config": config}).to_string(),
            )
            .unwrap();
        };
        write_patch(
            serde_json::json!({"external-controller":"127.0.0.1:9090", "secret":"newer-fixture"}),
        );
        let endpoint = detect_flclash(&root).unwrap();
        assert!(
            matches!(endpoint.address, ControllerAddress::Tcp(address) if address.port() == 9090)
        );
        assert_eq!(endpoint.secret.as_deref(), Some("newer-fixture"));
        write_patch(serde_json::json!({"external-controller":"", "secret":"newer-fixture"}));
        assert!(
            detect_flclash(&root).is_none(),
            "disabled live settings must not revive the older YAML endpoint"
        );
        write_patch(serde_json::Value::Null);
        assert!(detect_flclash(&root).is_none());
        std::fs::write(
            &prefs,
            serde_json::json!({"flutter.config":"{"}).to_string(),
        )
        .unwrap();
        assert!(detect_flclash(&root).is_none());
        std::fs::remove_file(&prefs).unwrap();
        assert!(
            matches!(detect_flclash(&root).unwrap().address, ControllerAddress::Tcp(address) if address.port() == 9091)
        );
        let json = root.join("generated.JSON");
        std::fs::write(
            &json,
            "\u{feff}{\"experimental\":{\"clash_api\":{\"external_controller\":\"127.0.0.1:9092\"}}}",
        )
        .unwrap();
        let endpoint = crate::proxy_trace::detect_controller_from_config(&json).unwrap();
        assert!(
            matches!(endpoint.address, ControllerAddress::Tcp(address) if address.port() == 9092)
        );
        std::fs::remove_file(&json).unwrap();
        std::fs::remove_file(&yaml).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
