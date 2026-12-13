use std::collections::BTreeMap;

use netfacet_protocol::{proxy_catalog::match_proxy_core, *};

use crate::{CoreError, Result, identity::*, invalid};

/// Policy for unfiltered App aggregates. The underlying facts and both rule flags stay intact.
pub fn excludes_from_app_net(flags: RuleFlags) -> bool {
    flags.is_proxy_core || flags.exclude_from_app_total
}

#[derive(Debug, Clone)]
pub struct RuleSet {
    pub(crate) revision: Revision,
    pub(crate) rows: BTreeMap<Id, RuleRow>,
    pub(crate) apps: BTreeMap<Id, AppIdentity>,
    pub(crate) next_id: Id,
    effective: BTreeMap<Id, EffectiveRule>,
    pub(crate) display_values: BTreeMap<Id, String>,
}

impl Default for RuleSet {
    fn default() -> Self {
        Self {
            revision: 0,
            rows: BTreeMap::new(),
            apps: BTreeMap::new(),
            next_id: 1,
            effective: BTreeMap::new(),
            display_values: BTreeMap::new(),
        }
    }
}

impl RuleSet {
    pub fn new(apps: impl IntoIterator<Item = AppIdentity>) -> Self {
        let mut rules = Self::default();
        rules.register_apps(apps);
        rules
    }
    pub fn register_app(&mut self, app: AppIdentity) {
        self.register_apps(std::iter::once(app));
    }
    /// Refresh rule flags only for the identities that changed.
    pub fn register_apps(&mut self, apps: impl IntoIterator<Item = AppIdentity>) {
        for app in apps {
            if self.apps.get(&app.id) == Some(&app) {
                continue;
            }
            self.effective.insert(app.id, self.effective(&app));
            self.apps.insert(app.id, app);
        }
    }
    pub fn revision(&self) -> Revision {
        self.revision
    }
    pub fn snapshot(&self) -> RulesSnapshot {
        RulesSnapshot {
            revision: self.revision,
            rows: self
                .rows
                .values()
                .cloned()
                .map(|mut row| {
                    if let Some(display) = self.display_values.get(&row.id) {
                        row.draft.matcher = match row.draft.matcher {
                            RuleMatch::Path(_) => RuleMatch::Path(display.clone()),
                            RuleMatch::Msix(_) => RuleMatch::Msix(display.clone()),
                            RuleMatch::Exe(_) => RuleMatch::Exe(display.clone()),
                        };
                    }
                    row
                })
                .collect(),
        }
    }
    pub fn effective(&self, app: &AppIdentity) -> EffectiveRule {
        let path = app.exe_path.as_deref().and_then(|s| normalize_path(s).ok());
        let msix = app.msix_key.as_deref().and_then(|s| normalize_msix(s).ok());
        let exe = path.as_deref().and_then(|p| p.rsplit('\\').next());
        let winner = self
            .rows
            .values()
            .filter_map(|r| {
                let priority = match &r.draft.matcher {
                    RuleMatch::Path(s) if path.as_deref() == Some(s) => 3,
                    RuleMatch::Msix(s) if msix.as_deref() == Some(s) => 2,
                    RuleMatch::Exe(s) if exe == Some(s) => 1,
                    _ => return None,
                };
                Some((priority, r))
            })
            .max_by_key(|(p, _)| *p)
            .map(|(_, r)| r);
        EffectiveRule {
            rule_id: winner.map(|r| r.id),
            revision: self.revision,
            flags: winner.map(|r| r.draft.flags).unwrap_or_else(|| RuleFlags {
                is_proxy_core: path.is_some()
                    && app.exe_path.as_deref().and_then(match_proxy_core).is_some(),
                ..RuleFlags::default()
            }),
        }
    }
    pub fn flags(&self, id: Id) -> RuleFlags {
        self.effective.get(&id).map(|r| r.flags).unwrap_or_default()
    }
    fn rebuild(&mut self) {
        self.effective = self
            .apps
            .values()
            .map(|a| (a.id, self.effective(a)))
            .collect();
    }
    pub fn preview(&self, id: Option<Id>, draft: RuleDraft) -> Result<RulePreview> {
        let normalized = RuleDraft {
            matcher: normalize_match(&draft.matcher)?,
            flags: draft.flags,
        };
        let duplicate_rule_id = self
            .rows
            .values()
            .find(|r| Some(r.id) != id && r.draft.matcher == normalized.matcher)
            .map(|r| r.id);
        let mut single = Self::default();
        single.rows.insert(
            1,
            RuleRow {
                id: 1,
                draft: normalized.clone(),
                updated_ms: 0,
            },
        );
        let matched_apps: Vec<_> = self
            .apps
            .values()
            .filter(|a| single.effective(a).rule_id.is_some())
            .cloned()
            .collect();
        Ok(RulePreview {
            normalized,
            duplicate_rule_id,
            total_matches: matched_apps.len() as u32,
            matched_apps,
        })
    }
    fn check_revision(&self, expected: Revision) -> Result<()> {
        if expected == self.revision {
            Ok(())
        } else {
            Err(CoreError::Conflict)
        }
    }
    pub fn upsert(
        &mut self,
        id: Option<Id>,
        draft: RuleDraft,
        expected: Revision,
        now: TimestampMs,
    ) -> Result<Mutation> {
        self.check_revision(expected)?;
        if id.is_some_and(|id| !self.rows.contains_key(&id)) {
            return Err(CoreError::NotFound);
        }
        if id.is_none() && self.rows.len() >= MAX_RULE_COUNT {
            return Err(invalid("rule count limit"));
        }
        let display = match &draft.matcher {
            RuleMatch::Path(s) | RuleMatch::Msix(s) | RuleMatch::Exe(s) => s.clone(),
        };
        let preview = self.preview(id, draft)?;
        if preview.duplicate_rule_id.is_some() {
            return Err(CoreError::Conflict);
        }
        let id = id.unwrap_or_else(|| {
            let id = self.next_id;
            self.next_id += 1;
            id
        });
        self.rows.insert(
            id,
            RuleRow {
                id,
                draft: preview.normalized,
                updated_ms: now,
            },
        );
        self.revision += 1;
        self.display_values.insert(id, display);
        self.rebuild();
        Ok(Mutation {
            revision: self.revision,
            affected_ids: vec![id],
        })
    }
    pub fn delete(&mut self, ids: &[Id], expected: Revision) -> Result<Mutation> {
        self.check_revision(expected)?;
        if ids.len() > MAX_BATCH_IDS {
            return Err(invalid("batch too large"));
        }
        if ids.iter().any(|id| !self.rows.contains_key(id)) {
            return Err(CoreError::NotFound);
        }
        for id in ids {
            self.rows.remove(id);
            self.display_values.remove(id);
        }
        self.revision += 1;
        self.rebuild();
        Ok(Mutation {
            revision: self.revision,
            affected_ids: ids.to_vec(),
        })
    }
    pub fn patch_apps(
        &mut self,
        ids: &[Id],
        patch: &RulePatch,
        expected: Revision,
        now: TimestampMs,
    ) -> Result<Mutation> {
        self.check_revision(expected)?;
        if ids.len() > MAX_BATCH_IDS {
            return Err(invalid("batch too large"));
        }
        // Resolve every target against the SAME pre-mutation effective state.
        let drafts: Vec<_> = ids
            .iter()
            .map(|id| {
                let app = self.apps.get(id).ok_or(CoreError::NotFound)?;
                let matcher = RuleMatch::Path(normalize_path(
                    app.exe_path
                        .as_deref()
                        .ok_or_else(|| invalid("path unresolved"))?,
                )?);
                let mut flags = self.effective(app).flags;
                if let Some(v) = patch.hide_from_ranking {
                    flags.hide_from_ranking = v;
                }
                if let Some(v) = patch.exclude_from_app_total {
                    flags.exclude_from_app_total = v;
                }
                if let Some(v) = patch.is_proxy_core {
                    flags.is_proxy_core = v;
                }
                if let Some(v) = patch.disable_app_capture {
                    flags.disable_app_capture = v;
                }
                Ok(RuleDraft { matcher, flags })
            })
            .collect::<Result<_>>()?;
        let mut next = self.clone();
        for draft in drafts {
            let id = next
                .rows
                .values()
                .find(|r| r.draft.matcher == draft.matcher)
                .map(|r| r.id);
            next.upsert(id, draft, next.revision, now)?;
        }
        next.revision = self.revision + 1;
        next.rebuild();
        *self = next;
        Ok(Mutation {
            revision: self.revision,
            affected_ids: ids.to_vec(),
        })
    }
}
