use std::collections::HashMap;

use netfacet_protocol::*;

use crate::{CoreError, Result, invalid};

pub fn normalize_path(path: &str) -> Result<String> {
    let path = normalize_image_path(path)?;
    normalize_exe(path.rsplit('\\').next().unwrap())?;
    Ok(path)
}

pub(crate) fn normalize_image_path(path: &str) -> Result<String> {
    // A running Win32 image can be a PE with a different filename extension.
    let mut path = path.replace('/', "\\");
    if path
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("\\\\?\\UNC\\"))
    {
        path = format!("\\\\{}", &path[8..]);
    } else if let Some(rest) = path.strip_prefix("\\\\?\\") {
        path = rest.into();
    }
    let absolute = (path.as_bytes().get(1) == Some(&b':')
        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(2) == Some(&b'\\'))
        || path.starts_with("\\\\");
    if !absolute
        || path
            .chars()
            .any(|c| c.is_control() || "*?<>|\"".contains(c))
    {
        return Err(invalid(
            "expected resolved absolute EXE path without wildcards",
        ));
    }
    let parts: Vec<_> = path.split('\\').filter(|s| !s.is_empty()).collect();
    if parts
        .iter()
        .any(|s| *s == "." || *s == ".." || s.ends_with([' ', '.']))
    {
        return Err(invalid("path must already be resolved"));
    }
    if path.starts_with("\\\\") && parts.len() < 3 {
        return Err(invalid("UNC path needs server, share and EXE"));
    }
    if parts.len() < 2 || path.ends_with('\\') {
        return Err(invalid("expected image filename"));
    }
    if parts
        .iter()
        .enumerate()
        .any(|(i, s)| s.contains(':') && !(i == 0 && s.len() == 2 && s.ends_with(':')))
    {
        return Err(invalid("path must not contain alternate data streams"));
    }
    // The Windows boundary supplies the final resolved path; retain a stable comparison key.
    let prefix = if path.starts_with("\\\\") { "\\\\" } else { "" };
    Ok(format!("{prefix}{}", parts.join("\\")).to_lowercase())
}

pub fn normalize_exe(exe: &str) -> Result<String> {
    if exe.len() <= 4
        || !exe.to_ascii_lowercase().ends_with(".exe")
        || exe
            .chars()
            .any(|c| c.is_control() || "\\/:*?<>|\"".contains(c))
        || exe.ends_with([' ', '.'])
    {
        return Err(invalid("expected EXE filename"));
    }
    Ok(exe.to_lowercase())
}

pub fn normalize_msix(family: &str) -> Result<String> {
    let (name, publisher) = family
        .rsplit_once('_')
        .ok_or_else(|| invalid("expected package family name"))?;
    if !(3..=50).contains(&name.len())
        || publisher.len() != 13
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || !publisher
            .to_ascii_lowercase()
            .bytes()
            .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
    {
        return Err(invalid("invalid package family name"));
    }
    Ok(family.to_ascii_lowercase())
}

pub fn normalize_match(matcher: &RuleMatch) -> Result<RuleMatch> {
    Ok(match matcher {
        RuleMatch::Path(s) => RuleMatch::Path(normalize_path(s)?),
        RuleMatch::Msix(s) => RuleMatch::Msix(normalize_msix(s)?),
        RuleMatch::Exe(s) => RuleMatch::Exe(normalize_exe(s)?),
    })
}

pub fn msix_match(app: &AppIdentity) -> Result<RuleMatch> {
    Ok(RuleMatch::Msix(normalize_msix(
        app.msix_key.as_deref().ok_or(CoreError::NoMsixIdentity)?,
    )?))
}

pub fn app_key(app: &AppIdentity, package_relative_exe: Option<&str>) -> Result<String> {
    if let Some(family) = &app.msix_key {
        let relative = package_relative_exe
            .ok_or_else(|| invalid("MSIX needs package-relative EXE"))?
            .replace('/', "\\");
        if relative.starts_with('\\')
            || relative.contains(':')
            || relative
                .split('\\')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(invalid("invalid package-relative EXE"));
        }
        let relative_key = normalize_image_path(&format!("C:\\{relative}"))?;
        Ok(format!(
            "msix:{}:{}",
            normalize_msix(family)?,
            &relative_key[3..]
        ))
    } else {
        Ok(format!(
            "path:{}",
            normalize_image_path(
                app.exe_path
                    .as_deref()
                    .ok_or_else(|| invalid("application path unresolved"))?
            )?
        ))
    }
}

pub fn normalize_guid(value: &str) -> Result<String> {
    let value = value
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(value);
    if value.len() != 36
        || !value.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(invalid("invalid interface/profile GUID"));
    }
    Ok(value.to_ascii_lowercase())
}

pub fn network_key(identity: &NetworkIdentity) -> Result<(&'static str, String)> {
    match identity {
        NetworkIdentity::Profile { profile_guid, .. } => {
            Ok(("profile", normalize_guid(profile_guid)?))
        }
        NetworkIdentity::Adapter { interface_guid, .. } => {
            Ok(("adapter", normalize_guid(interface_guid)?))
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProcessIdentity {
    pub key: ProcessKey,
    pub app_id: Option<Id>,
    pub start_ms: TimestampMs,
    pub end_ms: Option<TimestampMs>,
}

#[derive(Debug, Default)]
pub struct ProcessIndex {
    processes: HashMap<ProcessKey, ProcessIdentity>,
}

impl ProcessIndex {
    pub fn insert(&mut self, process: ProcessIdentity) {
        self.processes.insert(process.key, process);
    }
    pub fn resolve(
        &self,
        key: Option<ProcessKey>,
        event_ms: TimestampMs,
    ) -> Option<&ProcessIdentity> {
        let process = self.processes.get(&key?)?;
        (event_ms >= process.start_ms && process.end_ms.is_none_or(|end| event_ms < end))
            .then_some(process)
    }
    pub fn expire(&mut self, now_ms: TimestampMs) {
        self.processes.retain(|_, p| {
            p.end_ms
                .is_none_or(|end| now_ms.saturating_sub(end) <= 30_000)
        });
    }
}
