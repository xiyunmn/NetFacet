//! Table events, selection and column layout.
use super::Apps;
use crate::{
    NetFacetApp,
    icons::ExeIconCache,
    state::{NetFacetViewModel, detail_target_for_app, row_key_for_app_row},
    theme::Palette,
    views::apps_page::{AppsTableDelegate, AppsVisibleRow},
};
use gpui_kit::{
    Context, Entity, Modifiers, Subscription, Window,
    component::table::{TableEvent, TableState},
};
use netfacet_protocol::{AppRow, SortField};
use netfacet_view_logic::selection::RowKey as LogicRowKey;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

impl Apps {
    pub(super) fn subscribe_table(
        apps_table: &Entity<TableState<AppsTableDelegate>>,
        window: &mut Window,
        cx: &mut Context<NetFacetApp>,
    ) -> Subscription {
        cx.subscribe_in(
            apps_table,
            window,
            |this, table, ev: &TableEvent, _window, cx| match ev {
                TableEvent::SelectRow(row_ix) => {
                    if this.apps.pending_sync_rows.front() == Some(row_ix) {
                        this.apps.pending_sync_rows.pop_front();
                        return;
                    }
                    let clicked_row = this.last_apps_table_click_row.take();
                    let is_mouse_click = clicked_row == Some(*row_ix);
                    let (ordered, row_opt, nearest_item_ix) = {
                        let d = table.read(cx).delegate();
                        let moving_down =
                            this.apps.last_cursor_row.is_none_or(|prev| *row_ix >= prev);
                        (
                            d.ordered_row_keys(),
                            d.row_at(*row_ix).cloned(),
                            d.find_nearest_item_index(*row_ix, moving_down),
                        )
                    };
                    match row_opt {
                        Some(AppsVisibleRow::ProxyGroupHeader { .. }) => {
                            if is_mouse_click {
                                this.vm.view.proxy_group_collapsed =
                                    !this.vm.view.proxy_group_collapsed;
                                this.sync_apps_table(cx);
                                cx.notify();
                            } else if let Some(target_ix) = nearest_item_ix {
                                if let Some(AppsVisibleRow::Item(item)) =
                                    table.read(cx).delegate().row_at(target_ix).cloned()
                                {
                                    this.select_apps_item_row(&item, false, false, &ordered, cx);
                                }
                            } else {
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            }
                        }
                        Some(AppsVisibleRow::RegularGroupHeader { .. }) => {
                            if is_mouse_click {
                                // Section headers are non-selectable: restore TableState cursor to the real selected app.
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            } else if let Some(target_ix) = nearest_item_ix {
                                if let Some(AppsVisibleRow::Item(item)) =
                                    table.read(cx).delegate().row_at(target_ix).cloned()
                                {
                                    this.select_apps_item_row(&item, false, false, &ordered, cx);
                                }
                            } else {
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            }
                        }
                        Some(AppsVisibleRow::Item(item)) => {
                            let (ctrl, shift) = if is_mouse_click {
                                let mods = this.last_click_modifiers.get();
                                (mods.control || mods.platform, mods.shift)
                            } else {
                                (false, false)
                            };
                            this.select_apps_item_row(&item, ctrl, shift, &ordered, cx);
                        }
                        None => {}
                    }
                }
                TableEvent::ClearSelection => {
                    if this.apps.pending_clears > 0 {
                        this.apps.pending_clears -= 1;
                        return;
                    }
                    this.vm.view.apps_selection.clear();
                    this.apps.last_cursor_row = None;
                    this.sync_apps_table(cx);
                    cx.notify();
                }
                TableEvent::DoubleClickedRow(row_ix) => {
                    let row_opt = table.read(cx).delegate().row_at(*row_ix).cloned();
                    if let Some(AppsVisibleRow::Item(item)) = row_opt {
                        this.open_apps_detail(item.app.id, detail_target_for_app(&item));
                        cx.notify();
                    }
                }
                TableEvent::RightClickedRow(Some(row_ix)) => {
                    this.prepare_apps_context_target(*row_ix, cx);
                }
                TableEvent::ColumnWidthsChanged(widths) => {
                    this.vm.view.apps_columns_user_resized = true;
                    let keys: Vec<&'static str> = table
                        .read(cx)
                        .delegate()
                        .visible_columns
                        .iter()
                        .map(|(d, _)| d.key)
                        .collect();
                    for (key, width) in keys.into_iter().zip(widths.iter()) {
                        this.vm
                            .prefs
                            .apps_table_layout
                            .column_widths
                            .insert(key.to_string(), f32::from(*width));
                    }
                    // Live-update delegate column widths so app-name multi-badge collapsing
                    // responds immediately during and after column resizing.
                    table.update(cx, |t, cx| {
                        for (col_entry, width) in t
                            .delegate_mut()
                            .visible_columns
                            .iter_mut()
                            .zip(widths.iter())
                        {
                            col_entry.1 = f32::from(*width);
                        }
                        cx.notify();
                    });
                    this.save_preferences();
                    cx.notify();
                }
                TableEvent::MoveColumn(from_ix, to_ix) => {
                    this.vm
                        .prefs
                        .apps_table_layout
                        .move_visible_column(*from_ix, *to_ix);
                    this.save_preferences();
                    cx.notify();
                }
                _ => {}
            },
        )
    }
}

impl NetFacetApp {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_apps_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        weak: gpui_kit::WeakEntity<Self>,
        last_click_modifiers: Rc<Cell<Modifiers>>,
        last_click_row: Rc<Cell<Option<usize>>>,
        awaiting_root_menu: Rc<Cell<bool>>,
        container_width: f32,
    ) -> AppsTableDelegate {
        let mut delegate =
            AppsTableDelegate::from_vm_with_width(vm, pal, icon_cache, container_width);
        delegate.last_click_modifiers = last_click_modifiers;
        delegate.last_click_row = last_click_row;
        delegate.awaiting_root_menu = awaiting_root_menu;
        let weak_sort = weak.clone();
        delegate.on_sort_changed = Some(Box::new(move |field, desc, _window, cx| {
            let weak_inner = weak_sort.clone();
            cx.defer(move |cx| {
                let _ = weak_inner.update(cx, |this, cx| {
                    this.apply_apps_sort(field, desc, cx);
                });
            });
        }));
        delegate.on_icon_enqueued = Some(Box::new(move |cx| {
            let weak_inner = weak.clone();
            cx.defer(move |cx| {
                let _ = weak_inner.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }));
        delegate
    }

    pub fn apply_apps_sort(&mut self, field: SortField, desc: bool, cx: &mut Context<Self>) {
        self.vm.query.apps_sort_field = field;
        self.vm.query.apps_sort_desc = desc;
        self.vm.view.apps_frozen_order.clear();
        self.request_apps_if_live();
        self.sync_apps_table(cx);
        if self.vm.view.is_apps_reorder_deferred() {
            self.capture_frozen_order_if_needed(cx);
        }
        cx.notify();
    }

    pub(super) fn capture_frozen_order_if_needed(&mut self, cx: &gpui_kit::App) {
        if self.vm.view.apps_frozen_order.is_empty() {
            self.vm.view.apps_frozen_order = self.apps_table.read(cx).delegate().ordered_row_keys();
        }
    }

    pub fn toggle_apps_column(&mut self, col_key: &str, cx: &mut Context<Self>) {
        let next_vis = !self.vm.prefs.apps_table_layout.is_visible(col_key);
        self.vm
            .prefs
            .apps_table_layout
            .set_visible(col_key, next_vis);
        self.save_preferences();
        self.sync_apps_table_with_columns(cx);
        cx.notify();
    }

    fn select_apps_item_row(
        &mut self,
        item: &AppRow,
        ctrl: bool,
        shift: bool,
        ordered: &[LogicRowKey],
        cx: &mut Context<Self>,
    ) {
        let key = row_key_for_app_row(item);
        self.vm.view.apps_selection.click(key, ctrl, shift, ordered);

        let ctx = self.apps_detail_context();
        let target = detail_target_for_app(item);
        let app_id = item.app.id;
        self.vm
            .view
            .detail
            .on_list_select(target, ctx, self.vm.prefs.open_detail_on_single_click);
        if self.vm.view.detail.open && !self.vm.view.detail.locked {
            self.request_detail_hosts(app_id);
        }
        self.sync_apps_table(cx);
        cx.notify();
    }

    /// Synchronizes GPUI `TableState.selected_row` strictly onto a visible real `AppRow` inside
    /// `vm.view.apps_selection` (or clears it if none), guaranteeing group headers are NEVER
    /// selected/highlighted while preserving keyboard Up/Down continuity from the active app row.
    pub(super) fn sync_apps_table_selection_cursor(&mut self, cx: &mut Context<Self>) {
        let desired_row = {
            let table = self.apps_table.read(cx);
            let del = table.delegate();
            let anchor_vis = self
                .vm
                .view
                .apps_selection
                .anchor()
                .filter(|k| self.vm.view.apps_selection.is_selected(k))
                .and_then(|k| del.visible_index_for_key(k));
            anchor_vis.or_else(|| {
                del.rows.iter().position(|r| match r {
                    AppsVisibleRow::Item(it) => self
                        .vm
                        .view
                        .apps_selection
                        .is_selected(&row_key_for_app_row(it)),
                    _ => false,
                })
            })
        };
        let current_sel = self.apps_table.read(cx).selected_row();
        self.apps.last_cursor_row = desired_row;
        match desired_row {
            Some(target_ix) => {
                if current_sel != Some(target_ix) {
                    self.apps.pending_sync_rows.push_back(target_ix);
                    self.apps_table.update(cx, |table, cx| {
                        table.set_selected_row(target_ix, cx);
                    });
                }
            }
            None => {
                if current_sel.is_some() {
                    self.apps.pending_clears = self.apps.pending_clears.saturating_add(1);
                    self.apps_table.update(cx, |table, cx| {
                        table.clear_selection(cx);
                    });
                }
            }
        }
    }

    fn current_apps_delegate(&self, cx: &Context<Self>) -> AppsTableDelegate {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        Self::build_apps_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak,
            self.last_click_modifiers.clone(),
            self.last_apps_table_click_row.clone(),
            self.apps.awaiting_root_menu.clone(),
            self.apps_table_width.get(),
        )
    }

    pub(super) fn sync_apps_table_delegate_only(&mut self, cx: &mut Context<Self>) {
        let next = self.current_apps_delegate(cx);
        self.apps_table.update(cx, |table, cx| {
            *table.delegate_mut() = next;
            cx.notify();
        });
    }

    pub fn sync_apps_table(&mut self, cx: &mut Context<Self>) {
        self.sync_apps_table_delegate_only(cx);
        self.sync_apps_table_selection_cursor(cx);
    }

    pub fn sync_apps_table_with_columns(&mut self, cx: &mut Context<Self>) {
        let next = self.current_apps_delegate(cx);
        self.apps_table.update(cx, |table, cx| {
            *table.delegate_mut() = next;
            table.refresh(cx);
            cx.notify();
        });
        self.sync_apps_table_selection_cursor(cx);
    }
}
