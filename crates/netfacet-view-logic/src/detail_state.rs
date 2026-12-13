//! Selection and lock state for the details panel.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailTarget {
    App { app_id: i64 },
    Process { app_id: i64, pid: u32, start_time_utc: i64 },
    Device { device_id: i64, mac: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailSourceContext {
    pub period_label: String,
    pub from_unix: i64,
    pub to_unix: i64,
    pub network_label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailState {
    pub open: bool,
    pub locked: bool,
    pub target: Option<DetailTarget>,
    pub source_ctx: Option<DetailSourceContext>,
}

impl DetailState {
    /// Called on single-click in a list: respects `locked`, only switches target when unlocked.
    pub fn on_list_select(
        &mut self,
        target: DetailTarget,
        source_ctx: DetailSourceContext,
        open_on_single_click: bool,
    ) {
        if self.locked {
            return;
        }
        if self.open || open_on_single_click {
            self.open = true;
            self.target = Some(target);
            self.source_ctx = Some(source_ctx);
        }
    }

    /// Called on explicit "View Details" command or double-click.
    pub fn open_explicit(&mut self, target: DetailTarget, source_ctx: DetailSourceContext) {
        self.open = true;
        self.locked = false;
        self.target = Some(target);
        self.source_ctx = Some(source_ctx);
    }

    pub fn toggle_lock(&mut self) {
        if self.open && self.target.is_some() {
            self.locked = !self.locked;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.locked = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(label: &str) -> DetailSourceContext {
        DetailSourceContext {
            period_label: label.to_string(),
            from_unix: 0,
            to_unix: 100,
            network_label: "全部物理网络".to_string(),
        }
    }

    #[test]
    fn ui04_locked_detail_ignores_list_selection_changes() {
        let mut detail = DetailState::default();
        detail.open_explicit(DetailTarget::App { app_id: 1 }, ctx("今日"));
        detail.toggle_lock();
        assert!(detail.locked);

        // Single-clicking another app (even with open_on_single_click = true) must NOT overwrite locked target.
        detail.on_list_select(DetailTarget::App { app_id: 2 }, ctx("近 7 天"), true);
        assert_eq!(detail.target, Some(DetailTarget::App { app_id: 1 }));
        assert_eq!(detail.source_ctx.as_ref().unwrap().period_label, "今日");
    }
}
