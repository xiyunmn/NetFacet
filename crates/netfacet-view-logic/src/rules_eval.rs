//! Application rule precedence (path, MSIX, EXE) and batch toggles.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleMatchType {
    Path,
    Msix,
    Exe,
}

impl RuleMatchType {
    pub fn priority(self) -> u8 {
        match self {
            RuleMatchType::Path => 3,
            RuleMatchType::Msix => 2,
            RuleMatchType::Exe => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuleFlags {
    pub hide_from_ranking: bool,
    pub exclude_from_app_total: bool,
    pub is_proxy_core: bool,
    pub disable_app_capture: bool,
}

impl RuleFlags {
    pub fn is_empty(self) -> bool {
        !self.hide_from_ranking
            && !self.exclude_from_app_total
            && !self.is_proxy_core
            && !self.disable_app_capture
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRuleSpec {
    pub id: i64,
    pub match_type: RuleMatchType,
    pub pattern: String,
    pub flags: RuleFlags,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDescriptor<'a> {
    pub exe: &'a str,
    pub path: Option<&'a str>,
    pub msix_family: Option<&'a str>,
}

pub fn rule_matches(rule: &AppRuleSpec, app: &AppDescriptor<'_>) -> bool {
    let pat = rule.pattern.trim();
    if pat.is_empty() {
        return false;
    }
    match rule.match_type {
        RuleMatchType::Path => app.path.is_some_and(|p| p.eq_ignore_ascii_case(pat)),
        RuleMatchType::Msix => app.msix_family.is_some_and(|m| m.eq_ignore_ascii_case(pat)),
        RuleMatchType::Exe => app.exe.eq_ignore_ascii_case(pat),
    }
}

/// Evaluates effective flags strictly from the SSOT rules table using `Path > MSIX > EXE` precedence.
pub fn evaluate_effective_flags(rules: &[AppRuleSpec], app: &AppDescriptor<'_>) -> (RuleFlags, Option<i64>) {
    let best = rules
        .iter()
        .filter(|r| rule_matches(r, app))
        .max_by_key(|r| (r.match_type.priority(), r.id));
    match best {
        Some(rule) => (rule.flags, Some(rule.id)),
        None => (RuleFlags::default(), None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriState {
    Off,
    Mixed,
    On,
}

impl TriState {
    pub fn from_bools<I: IntoIterator<Item = bool>>(iter: I) -> Self {
        let mut total = 0usize;
        let mut on = 0usize;
        for b in iter {
            total += 1;
            if b {
                on += 1;
            }
        }
        if total == 0 || on == 0 {
            TriState::Off
        } else if on == total {
            TriState::On
        } else {
            TriState::Mixed
        }
    }

    /// Clicking an `On` tri-state turns all off; clicking `Off` or `Mixed` turns all on.
    pub fn next_batch_value(self) -> bool {
        self != TriState::On
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rule_overrides_exe_rule() {
        let rules = vec![
            AppRuleSpec {
                id: 1,
                match_type: RuleMatchType::Exe,
                pattern: "mihomo.exe".into(),
                flags: RuleFlags { is_proxy_core: true, ..Default::default() },
            },
            AppRuleSpec {
                id: 2,
                match_type: RuleMatchType::Path,
                pattern: r"D:\Test\mihomo.exe".into(),
                flags: RuleFlags { is_proxy_core: false, hide_from_ranking: true, ..Default::default() },
            },
        ];
        let app = AppDescriptor {
            exe: "mihomo.exe",
            path: Some(r"D:\Test\mihomo.exe"),
            msix_family: None,
        };
        let (flags, matched_id) = evaluate_effective_flags(&rules, &app);
        assert_eq!(matched_id, Some(2));
        assert!(!flags.is_proxy_core);
        assert!(flags.hide_from_ranking);
    }

    #[test]
    fn ui07_tri_state_batch_toggle_is_symmetric() {
        assert_eq!(TriState::from_bools([true, true]), TriState::On);
        assert!(!TriState::On.next_batch_value());
        assert_eq!(TriState::from_bools([true, false]), TriState::Mixed);
        assert!(TriState::Mixed.next_batch_value());
        assert_eq!(TriState::from_bools([false, false]), TriState::Off);
        assert!(TriState::Off.next_batch_value());
    }
}
