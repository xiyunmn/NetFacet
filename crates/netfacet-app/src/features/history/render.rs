use std::rc::Rc;

use crate::{
    NetFacetApp,
    state::BackendMode,
    theme::Palette,
    views::{
        history_page::{HistoryHandlers, HistoryTimeInputs, render_history_page},
        ui_kit::SharedCalendarRange,
    },
};
use gpui_kit::{Context, point, prelude::IntoElement, px};
use netfacet_protocol::{DataSource, Direction, NetworkSelection, Scope, SortField};
use netfacet_view_logic::history_nav::{
    Granularity, HistoryBucketKey, HistoryView, parse_and_validate_daily_hours,
    parse_and_validate_exact_hours,
};

impl NetFacetApp {
    pub(crate) fn render_history(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let handlers = HistoryHandlers {
            on_view: Rc::new(|this: &mut Self, view, _, cx| {
                this.scroll_history_to_section(view, cx);
                if this.vm.data.mode == BackendMode::LiveService
                    && !this.vm.data.history_section_loading.contains(&view)
                    && !this.section_has_matching_snapshot(view)
                {
                    this.request_history_for_section(view, true);
                }
                cx.notify();
            }),
            on_scroll_sync: Rc::new(|this: &mut Self, window, cx| {
                this.sync_history_scroll_anchor(cx);
                let weak = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.sync_history_scroll_anchor(cx);
                    });
                });
            }),
            on_direction: Rc::new(|this: &mut Self, dir, _, cx| {
                this.vm.query.history_direction = dir;
                this.request_history_if_live();
                cx.notify();
            }),
            on_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                this.vm.query.history_scope = scope;
                if matches!(scope, Scope::Physical | Scope::Virtual) {
                    this.vm.query.history_drill_app_id = None;
                }
                this.request_history_if_live();
                cx.notify();
            }),
            on_source: Rc::new(|this: &mut Self, src, _, cx| {
                this.vm.query.history_source = src;
                this.request_history_if_live();
                cx.notify();
            }),
            on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                this.vm.view.history_calendar_open = open;
                Self::sync_calendar_entity(
                    &this.history_calendar,
                    this.vm.query.history_from_day,
                    this.vm.query.history_to_day,
                    window,
                    cx,
                );
                cx.notify();
            }),
            on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                this.vm.query.history_from_day = lo;
                this.vm.query.history_to_day = hi;
                this.vm.view.history_calendar_selected = this
                    .vm
                    .view
                    .history_calendar_selected
                    .filter(|day| (lo..=hi).contains(day));
                this.vm.view.history_calendar_hovered = None;
                this.vm.query.history_range_user_edited = true;
                this.vm.query.history_exact_hours = None;
                this.vm.query.history_exact_interval = None;
                this.vm.view.history_exact_hours_error = None;
                this.vm.view.history_calendar_open = false;
                Self::sync_calendar_entity(&this.history_calendar, lo, hi, window, cx);
                this.request_history_if_live();
                cx.notify();
            }),
            on_apply_custom_exact_hours: Rc::new(|this: &mut Self, _, cx| {
                let from_raw = this.hist_exact_from_input.read(cx).value().to_string();
                let to_raw = this.hist_exact_to_input.read(cx).value().to_string();
                match parse_and_validate_exact_hours(
                    this.vm.query.history_from_day,
                    this.vm.query.history_to_day,
                    &from_raw,
                    &to_raw,
                ) {
                    Ok((ef, et)) => {
                        if let Some(tz) = this.vm.data.history_timezone.as_ref() {
                            if let Err(tz_err) = tz.date_range_to_utc(
                                this.vm.query.history_from_day,
                                this.vm.query.history_to_day,
                                Some((ef, et)),
                                None,
                            ) {
                                this.vm.view.history_exact_hours_error = Some(tz_err);
                                cx.notify();
                                return;
                            }
                        }
                        this.vm.query.history_exact_hours = Some((ef, et));
                        this.vm.query.history_exact_interval = None;
                        this.vm.view.history_exact_hours_error = None;
                        this.request_history_if_live();
                    }
                    Err(err) => {
                        this.vm.view.history_exact_hours_error = Some(err);
                    }
                }
                cx.notify();
            }),
            on_clear_exact_hours: Rc::new(|this: &mut Self, window, cx| {
                this.vm.query.history_exact_hours = None;
                this.vm.query.history_exact_interval = None;
                this.vm.view.history_exact_hours_error = None;
                this.hist_exact_from_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.hist_exact_to_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.request_history_if_live();
                cx.notify();
            }),
            on_daily_hours: Rc::new(|this: &mut Self, dh, window, cx| {
                this.vm.query.history_daily_hours = dh;
                this.vm.view.history_daily_hours_error = None;
                let (fs, ts) = match dh {
                    Some((f, t)) => (format!("{f:02}"), format!("{t:02}")),
                    None => (String::new(), String::new()),
                };
                this.hist_daily_from_input
                    .update(cx, |inp, cx| inp.set_value(fs, window, cx));
                this.hist_daily_to_input
                    .update(cx, |inp, cx| inp.set_value(ts, window, cx));
                this.request_history_if_live();
                cx.notify();
            }),
            on_apply_custom_daily_hours: Rc::new(|this: &mut Self, _, cx| {
                let from_raw = this.hist_daily_from_input.read(cx).value().to_string();
                let to_raw = this.hist_daily_to_input.read(cx).value().to_string();
                match parse_and_validate_daily_hours(&from_raw, &to_raw) {
                    Ok((df, dt)) => {
                        this.vm.query.history_daily_hours = Some((df, dt));
                        this.vm.view.history_daily_hours_error = None;
                        this.request_history_if_live();
                    }
                    Err(err) => {
                        this.vm.view.history_daily_hours_error = Some(err);
                    }
                }
                cx.notify();
            }),
            on_granularity: Rc::new(|this: &mut Self, gran, _, cx| {
                if this.vm.query.history_granularity == gran {
                    return;
                }
                this.vm.query.history_granularity = gran;
                this.vm.view.history_trend_hovered = None;
                this.history_trend_scroll.set_offset(point(px(0.), px(0.)));
                this.refresh_history_section(HistoryView::Trend);
                cx.notify();
            }),
            on_toggle_trend_line: Rc::new(|this: &mut Self, line, _, cx| {
                this.vm.query.history_trend_line = line;
                this.vm.view.history_trend_hovered = None;
                cx.notify();
            }),
            on_hover_trend_bucket: Rc::new(|this: &mut Self, hovered, _, cx| {
                if this.vm.view.history_trend_hovered != hovered {
                    this.vm.view.history_trend_hovered = hovered;
                    cx.notify();
                }
            }),
            on_hover_calendar_day: Rc::new(|this: &mut Self, hovered, _, cx| {
                if this.vm.view.history_calendar_hovered != hovered {
                    this.vm.view.history_calendar_hovered = hovered;
                    cx.notify();
                }
            }),
            on_select_calendar_day: Rc::new(|this: &mut Self, day, _, cx| {
                if this.vm.view.history_calendar_selected != Some(day) {
                    this.vm.view.history_calendar_selected = Some(day);
                    cx.notify();
                }
            }),
            on_breakdown_limit: Rc::new(|this: &mut Self, lim, _, cx| {
                this.vm.query.history_breakdown_limit = lim;
                this.refresh_history_section(HistoryView::Breakdown);
                cx.notify();
            }),
            on_breakdown_sort: Rc::new(|this: &mut Self, dir, _, cx| {
                this.vm.query.history_breakdown_sort = dir;
                this.refresh_history_section(HistoryView::Breakdown);
                cx.notify();
            }),
            on_table_group_by: Rc::new(|this: &mut Self, gb, _, cx| {
                this.vm.query.history_view = HistoryView::Table;
                this.vm.query.history_table_group_by = gb;
                this.refresh_history_section(HistoryView::Table);
                cx.notify();
            }),
            on_table_sort: Rc::new(|this: &mut Self, field, _, cx| {
                this.vm.query.history_view = HistoryView::Table;
                if this.vm.query.history_table_sort_field == field {
                    this.vm.query.history_table_sort_desc = !this.vm.query.history_table_sort_desc;
                } else {
                    this.vm.query.history_table_sort_field = field;
                    this.vm.query.history_table_sort_desc = field != SortField::Name;
                }
                this.refresh_history_section(HistoryView::Table);
                cx.notify();
            }),
            on_toggle_network: Rc::new(|this: &mut Self, net_id, _, cx| {
                this.toggle_history_network(net_id);
                cx.notify();
            }),
            on_select_all_networks: Rc::new(|this: &mut Self, _, cx| {
                this.select_all_history_networks();
                cx.notify();
            }),
            on_clear_networks: Rc::new(|this: &mut Self, _, cx| {
                this.clear_history_networks();
                cx.notify();
            }),
            on_drill_bucket: Rc::new(|this: &mut Self, bucket_key, window, cx| {
                let snap = this.capture_history_snapshot();
                this.vm.view.history_drill_stack.push(snap);
                this.vm.view.history_exact_hours_error = None;
                this.vm.view.history_trend_hovered = None;
                this.vm.query.history_range_user_edited = true;
                match bucket_key {
                    HistoryBucketKey::Month {
                        start_day, end_day, ..
                    }
                    | HistoryBucketKey::Week { start_day, end_day } => {
                        this.vm.query.history_from_day = start_day;
                        this.vm.query.history_to_day = end_day;
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.query.history_granularity = Granularity::Day;
                        Self::sync_calendar_entity(
                            &this.history_calendar,
                            start_day,
                            end_day,
                            window,
                            cx,
                        );
                        this.hist_exact_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_exact_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.scroll_history_to_section(HistoryView::Trend, cx);
                    }
                    HistoryBucketKey::Day { day } => {
                        this.vm.query.history_from_day = day;
                        this.vm.query.history_to_day = day;
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.query.history_granularity = Granularity::Hour;
                        Self::sync_calendar_entity(&this.history_calendar, day, day, window, cx);
                        this.hist_exact_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_exact_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.scroll_history_to_section(HistoryView::Trend, cx);
                    }
                    HistoryBucketKey::Hour {
                        day,
                        hour,
                        utc_interval,
                    } => {
                        let next_h = (hour + 1).min(24);
                        this.vm.query.history_from_day = day;
                        this.vm.query.history_to_day = day;
                        this.vm.query.history_exact_hours = Some((hour, next_h));
                        this.vm.query.history_exact_interval = utc_interval;
                        Self::sync_calendar_entity(&this.history_calendar, day, day, window, cx);
                        this.hist_exact_from_input.update(cx, |inp, cx| {
                            inp.set_value(format!("{hour:02}"), window, cx);
                        });
                        this.hist_exact_to_input.update(cx, |inp, cx| {
                            inp.set_value(format!("{next_h:02}"), window, cx);
                        });
                        this.scroll_history_to_section(HistoryView::Breakdown, cx);
                    }
                }
                this.request_history_if_live();
                cx.notify();
            }),
            on_drill_day: Rc::new(|this: &mut Self, day_code, window, cx| {
                this.vm.view.history_calendar_hovered = None;
                this.vm.view.history_calendar_selected = Some(day_code);
                let mut snap = this.capture_history_snapshot();
                // The top of the viewport can still belong to the preceding section.
                snap.view = HistoryView::Calendar;
                this.vm.view.history_drill_stack.push(snap);
                this.vm.query.history_from_day = day_code;
                this.vm.query.history_to_day = day_code;
                this.vm.query.history_range_user_edited = true;
                this.vm.query.history_exact_hours = None;
                this.vm.query.history_exact_interval = None;
                this.vm.view.history_exact_hours_error = None;
                this.vm.query.history_granularity = Granularity::Hour;
                Self::sync_calendar_entity(&this.history_calendar, day_code, day_code, window, cx);
                this.hist_exact_from_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.hist_exact_to_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.scroll_history_to_section(HistoryView::Trend, cx);
                this.request_history_if_live();
                cx.notify();
            }),
            on_drill_app: Rc::new(|this: &mut Self, app_id, section, _, cx| {
                if this.vm.query.history_drill_app_id == Some(app_id) {
                    return;
                }
                let mut snap = this.capture_history_snapshot();
                snap.view = section;
                this.vm.view.history_drill_stack.push(snap);
                this.vm.query.history_drill_app_id = Some(app_id);
                this.scroll_history_to_section(HistoryView::Trend, cx);
                this.request_history_if_live();
                cx.notify();
            }),
            on_pop_drill: Rc::new(|this: &mut Self, window, cx| {
                if let Some(prev) = this.vm.view.history_drill_stack.pop() {
                    this.restore_history_snapshot(prev, window, cx);
                    this.request_history_if_live();
                }
                cx.notify();
            }),
            on_clear_filters: Rc::new(|this: &mut Self, window, cx| {
                this.vm.view.history_drill_stack.clear();
                this.history_tracker.borrow_mut().restore_levels = None;
                this.history_tracker.borrow_mut().treemap_levels.clear();
                this.vm.query.history_drill_app_id = None;
                this.vm.query.history_exact_hours = None;
                this.vm.query.history_exact_interval = None;
                this.vm.query.history_daily_hours = None;
                this.vm.view.history_exact_hours_error = None;
                this.vm.view.history_daily_hours_error = None;
                this.vm.query.history_direction = Direction::Total;
                this.vm.query.history_source = DataSource::Captured;
                let scope = this.vm.query.history_scope;
                this.vm
                    .query
                    .history_nets_by_scope
                    .insert(scope, NetworkSelection::AllEligible {});
                this.hist_exact_from_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.hist_exact_to_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.hist_daily_from_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.hist_daily_to_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                this.request_history_if_live();
                cx.notify();
            }),
            on_export_csv: Rc::new(|this: &mut Self, _, cx| {
                this.start_history_csv_export(cx);
            }),
        };
        render_history_page(
            &self.vm,
            pal,
            SharedCalendarRange {
                calendar: &self.history_calendar,
                committed_from_day: self.vm.query.history_from_day,
                committed_to_day: self.vm.query.history_to_day,
                open: self.vm.view.history_calendar_open,
                week_start: self.vm.prefs.week_start,
            },
            HistoryTimeInputs {
                exact_from: &self.hist_exact_from_input,
                exact_to: &self.hist_exact_to_input,
                daily_from: &self.hist_daily_from_input,
                daily_to: &self.hist_daily_to_input,
            },
            &self.history_scroll,
            &self.history_trend_scroll,
            &self.history_tracker,
            self.history_trend_bounds.clone(),
            cx,
            handlers,
        )
    }
}
