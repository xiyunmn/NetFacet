use super::*;

#[gpui_kit::test]
fn locked_detail_ignores_single_click_and_right_click(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.double_click(("ov-rank", 1_u64), cx);
        window.render_frame(cx);
        assert!(window.try_find("detail-panel").is_some());
        assert_eq!(
            app.read(cx).vm.view.detail.target,
            Some(DetailTarget::App { app_id: 1 })
        );

        window.click("detail-lock", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.detail.locked);

        app.update(cx, |this, _| this.vm.prefs.open_detail_on_single_click = true);
        window.click(("ov-rank", 3_u64), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.detail.target,
            Some(DetailTarget::App { app_id: 1 })
        );

        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        let regular_rows = apps_regular_row_indices(&app, cx);
        assert!(regular_rows.len() >= 2);
        window.click(("app-row", regular_rows[0]), cx);
        window.right_click(("app-row", regular_rows[1]), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(app.read(cx).vm.view.detail.locked);
        assert_eq!(
            app.read(cx).vm.view.detail.target,
            Some(DetailTarget::App { app_id: 1 })
        );
    });
}

#[gpui_kit::test]
fn ctrl_shift_selection_matches_real_header_click_sorted_order(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    // Switch to Apps tab & click REAL column 0 ("应用") sort icon twice: Default -> Desc -> Asc
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        window.click(("icon-sort", 0_usize), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.apps_sort_field, SortField::Name);
        assert!(app.read(cx).vm.query.apps_sort_desc);
        window.click(("icon-sort", 0_usize), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.apps_sort_field, SortField::Name);
        assert!(!app.read(cx).vm.query.apps_sort_desc);
    })
    .unwrap();

    let ordered: Vec<LogicRowKey> = cx.update(|cx| {
        app.read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()
    });
    // Proxy Core group is pinned at the very top (row 0 = header, row 1 = Clash App(2));
    // regular apps follow sorted by name asc: Adobe Telemetry (5), Google Chrome (1), Microsoft Store (4), Steam (3)
    assert_eq!(ordered[0], LogicRowKey::App(2));
    assert_eq!(ordered[1], LogicRowKey::App(5));
    assert_eq!(ordered[2], LogicRowKey::App(1));
    assert_eq!(ordered[3], LogicRowKey::App(4));

    // Click first regular app (Adobe Telemetry), then Shift-click third regular app (Microsoft Store)
    let reg_rows = cx.update(|cx| apps_regular_row_indices(&app, cx));
    assert!(reg_rows.len() >= 4);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("app-row", reg_rows[0]), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click_with_modifiers(("app-row", reg_rows[2]), Modifiers::shift(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let sel = &app.read(cx).vm.view.apps_selection;
        assert_eq!(sel.len(), 3);
        assert!(sel.is_selected(&LogicRowKey::App(5)));
        assert!(sel.is_selected(&LogicRowKey::App(1)));
        assert!(sel.is_selected(&LogicRowKey::App(4)));
        assert!(!sel.is_selected(&LogicRowKey::App(3)));
    });

    // Ctrl-click second regular app to deselect ONLY Google Chrome
    cx.update_window(handle.into(), |_, window, cx| {
        window.click_with_modifiers(("app-row", reg_rows[1]), Modifiers::control(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let sel = &app.read(cx).vm.view.apps_selection;
        assert_eq!(sel.len(), 2);
        assert!(sel.is_selected(&LogicRowKey::App(5)));
        assert!(!sel.is_selected(&LogicRowKey::App(1)));
        assert!(sel.is_selected(&LogicRowKey::App(4)));
    });
}

#[gpui_kit::test]
fn process_view_selects_single_process_without_sibling(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        window.click("apps-grouping", cx);
        window.render_frame(cx);
        window.click("apps-group-process", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let (chrome_rows, first_chrome_ix) = cx.update(|cx| {
        assert_eq!(app.read(cx).vm.query.apps_grouping, AppGrouping::Process);
        let rows = &app.read(cx).apps_table.read(cx).delegate().rows;
        let chrome: Vec<(usize, LogicRowKey)> = rows
            .iter()
            .enumerate()
            .filter_map(|(ix, r)| match r {
                AppsVisibleRow::Item(it) if it.app.id == 1 => {
                    Some((ix, netfacet_app::state::row_key_for_app_row(it)))
                }
                _ => None,
            })
            .collect();
        let first_ix = chrome[0].0;
        (chrome, first_ix)
    });

    assert_eq!(chrome_rows.len(), 2, "Chrome must have two distinct processes");
    assert_ne!(chrome_rows[0].1, chrome_rows[1].1);

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("app-row", first_chrome_ix), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let sel = &app.read(cx).vm.view.apps_selection;
        assert_eq!(sel.len(), 1);
        assert!(sel.is_selected(&chrome_rows[0].1));
        assert!(!sel.is_selected(&chrome_rows[1].1));
    });
}

#[gpui_kit::test]
fn batch_tristate_context_menu_preserves_other_rule_flags(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (chrome_ix, adobe_ix) = cx.update(|cx| {
        let rows = &app.read(cx).apps_table.read(cx).delegate().rows;
        let c = rows
            .iter()
            .position(|r| matches!(r, AppsVisibleRow::Item(it) if it.app.id == 1))
            .unwrap();
        let a = rows
            .iter()
            .position(|r| matches!(r, AppsVisibleRow::Item(it) if it.app.id == 5))
            .unwrap();
        (c, a)
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("app-row", chrome_ix), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click_with_modifiers(("app-row", adobe_ix), Modifiers::control(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.right_click(("app-row", adobe_ix), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(app.read(cx).vm.view.apps_selection.len(), 2);
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_action(Box::new(CtxToggleExcludeFromTotal), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let apps = &app.read(cx).vm.data.apps;
        let chrome = apps.iter().find(|a| a.app.id == 1).unwrap();
        let adobe = apps.iter().find(|a| a.app.id == 5).unwrap();
        assert!(chrome.rule.flags.exclude_from_app_total);
        assert!(adobe.rule.flags.exclude_from_app_total);
        assert!(adobe.rule.flags.disable_app_capture);
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_action(Box::new(CtxToggleExcludeFromTotal), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let apps = &app.read(cx).vm.data.apps;
        let chrome = apps.iter().find(|a| a.app.id == 1).unwrap();
        let adobe = apps.iter().find(|a| a.app.id == 5).unwrap();
        assert!(!chrome.rule.flags.exclude_from_app_total);
        assert!(!adobe.rule.flags.exclude_from_app_total);
        assert!(
            adobe.rule.flags.disable_app_capture,
            "Unchecking exclude_from_app_total must NOT wipe disable_app_capture"
        );
    });
}

#[gpui_kit::test]
fn chinese_input_preserves_focus_and_text_across_live_ticks(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        window.click("apps-search", cx);
        window.input("代理", cx);
    })
    .unwrap();
    cx.run_until_parked();

    for _ in 0..3 {
        cx.update(|cx| app.update(cx, |this, cx| this.tick_live_sample(cx)));
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    cx.update_window(handle.into(), |_, window, cx| {
        let search = window.find("apps-search");
        assert_eq!(search.focused(), Some(true));
        assert_eq!(search.value(), Some("代理"));
        window.input(" Chrome", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("apps-search").focused(), Some(true));
        assert_eq!(app.read(cx).vm.query.apps_search, "代理 Chrome");
    })
    .unwrap();
}

#[gpui_kit::test]
fn live_sort_deferred_on_hover_and_recovers_after_esc_or_outside_click(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    // The download rate follows the upload rate.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        let keys = app.read(cx).apps_table.read(cx).delegate().visible_column_keys();
        assert_eq!(keys[1], "rate_up");
        assert_eq!(keys[2], "rate_down");
        window.click(("icon-sort", 2_usize), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.apps_sort_field, SortField::RxRate);
        assert!(app.read(cx).vm.query.apps_sort_desc);
    })
    .unwrap();

    let initial_first = cx.update(|cx| {
        let keys = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys();
        assert_eq!(keys[0], LogicRowKey::App(2)); // Proxy core pinned at top
        keys[1].clone()
    });
    assert_eq!(initial_first, LogicRowKey::App(1)); // Chrome (first regular app)

    // 1. Hover deferral + hover-leave recovery
    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("apps-table-wrap", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    for _ in 0..12 {
        cx.update(|cx| app.update(cx, |this, cx| this.tick_live_sample(cx)));
    }
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.update(|cx| {
        assert!(app.read(cx).vm.view.apps_table_hovered);
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(first, LogicRowKey::App(1));
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("sidebar-collapse", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(!app.read(cx).vm.view.apps_table_hovered);
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(first, LogicRowKey::App(3)); // Steam now faster than Chrome
    });

    // 2. Context menu deferral + Escape dismiss recovery!
    cx.update_window(handle.into(), |_, window, cx| {
        let first_reg = apps_regular_row_indices(&app, cx)[0];
        window.right_click(("app-row", first_reg), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Move pointer off the table so ONLY apps_context_menu_open keeps sorting deferred
    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("sidebar-collapse", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Boost Chrome back above Steam while context menu is open -> MUST stay frozen (Steam as first regular row)!
    cx.update(|cx| {
        assert!(app.read(cx).vm.view.apps_context_menu_open);
        assert!(!app.read(cx).vm.view.apps_table_hovered);
        app.update(cx, |this, cx| {
            for row in &mut this.vm.data.apps {
                if row.app.id == 1 {
                    if let Some(rate) = &mut row.rate {
                        rate.rx_bytes_per_sec = 20_000_000.0;
                    }
                }
            }
            this.sync_apps_table(cx);
        });
    });
    cx.update(|cx| {
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(
            first,
            LogicRowKey::App(3),
            "Row order must stay frozen while context menu is open"
        );
    });

    // Press Escape to dismiss PopupMenu -> flag MUST clear and Chrome MUST immediately jump to first regular row!
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(
            !app.read(cx).vm.view.apps_context_menu_open,
            "Escape dismiss must clear apps_context_menu_open"
        );
        assert!(!app.read(cx).vm.view.is_apps_reorder_deferred());
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(
            first,
            LogicRowKey::App(1),
            "After Esc dismiss, Chrome (20 MB/s) must immediately sort to first regular row"
        );
    });

    // 3. Context menu deferral + Outside-click dismiss recovery!
    cx.update_window(handle.into(), |_, window, cx| {
        let first_reg = apps_regular_row_indices(&app, cx)[0];
        window.right_click(("app-row", first_reg), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("sidebar-collapse", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Boost Steam above Chrome while menu is open -> frozen at Chrome
    cx.update(|cx| {
        assert!(app.read(cx).vm.view.apps_context_menu_open);
        app.update(cx, |this, cx| {
            for row in &mut this.vm.data.apps {
                if row.app.id == 3 {
                    if let Some(rate) = &mut row.rate {
                        rate.rx_bytes_per_sec = 40_000_000.0;
                    }
                }
            }
            this.sync_apps_table(cx);
        });
    });
    cx.update(|cx| {
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(first, LogicRowKey::App(1));
    });

    // Click outside the menu (on sidebar-collapse) -> dismisses PopupMenu and recovers real-time sort!
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("sidebar-collapse", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(
            !app.read(cx).vm.view.apps_context_menu_open,
            "Outside click must clear apps_context_menu_open"
        );
        assert!(!app.read(cx).vm.view.is_apps_reorder_deferred());
        let first = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .ordered_row_keys()[1]
            .clone();
        assert_eq!(
            first,
            LogicRowKey::App(3),
            "After outside-click dismiss, Steam (40 MB/s) must immediately sort to first regular row"
        );
    });
}

#[gpui_kit::test]
fn apps_columns_proxy_top_and_multi_badge_collapse(cx: &mut TestAppContext) {
    use netfacet_app::views::apps_page::AppsVisibleRow;
    use netfacet_protocol::RuleFlags;

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // 1. Default column widths prioritize Name column (380px) while keeping numeric columns compact
        let widths = &app.read(cx).vm.prefs.apps_table_layout.column_widths;
        assert_eq!(widths.get("app"), Some(&380.0));
        assert_eq!(widths.get("rate_down"), Some(&108.0));
        assert_eq!(widths.get("total"), Some(&136.0));

        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);

        // 2. Proxy Core group is pinned at the very top (row 0 = ProxyGroupHeader, row 1 = Clash)
        // while `sum_total_bytes` strictly excludes proxy raw bytes
        let (row0_is_proxy_hdr, row1_is_proxy, net_total, proxy_bytes) = {
            let del = app.read(cx).apps_table.read(cx).delegate();
            let r0 = matches!(del.rows.first(), Some(AppsVisibleRow::ProxyGroupHeader { .. }));
            let r1 = matches!(del.rows.get(1), Some(AppsVisibleRow::Item(it)) if it.rule.flags.is_proxy_core);
            let proxy_b = match del.rows.get(1) {
                Some(AppsVisibleRow::Item(it)) => it.total.bytes.total(),
                _ => 0,
            };
            (r0, r1, del.sum_total_bytes, proxy_b)
        };
        assert!(row0_is_proxy_hdr, "Proxy group header must be pinned at row 0");
        assert!(row1_is_proxy, "Proxy core row must sit right beneath the top header");
        assert!(proxy_bytes > 0);
        let regular_sum: u64 = app
            .read(cx)
            .vm
            .data
            .apps
            .iter()
            .filter(|a| !a.rule.flags.is_proxy_core && !a.rule.flags.exclude_from_app_total)
            .map(|a| a.total.bytes.total())
            .sum();
        assert_eq!(
            net_total, regular_sum,
            "Net app summary must NEVER double-count Proxy Core raw traffic"
        );

        // 3. Multi-badge name cell: app with all 4 flags at narrow width collapses excess badges into `+N` (`apps-badge-more`)
        app.update(cx, |this, cx| {
            this.vm.query.apps_rule_filters.insert("hidden");
            if let Some(a) = this.vm.data.apps.iter_mut().find(|r| r.app.id == 1) {
                a.app.display_name = "Google Chrome Enterprise Browser Extended".into();
                a.rule.flags = RuleFlags {
                    disable_app_capture: true,
                    exclude_from_app_total: true,
                    hide_from_ranking: true,
                    is_proxy_core: true,
                };
            }
            this.vm
                .prefs
                .apps_table_layout
                .column_widths
                .insert("app".into(), 200.0);
            this.sync_apps_table(cx);
            cx.notify();
        });
        window.render_frame(cx);
        let chrome_row_ix = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .rows
            .iter()
            .position(|r| matches!(r, AppsVisibleRow::Item(it) if it.app.id == 1))
            .expect("Chrome row must be present");
        let more_chip = window
            .try_find(("apps-badge-more", chrome_row_ix))
            .expect("Narrow Name column with multiple badges must collapse overflow into +N chip");
        assert!(
            more_chip.label().unwrap_or("").starts_with('+'),
            "Collapsed badge chip must carry +N summary label"
        );

        // Widening Name column lets badges expand cleanly without +N collapse
        app.update(cx, |this, cx| {
            this.vm
                .prefs
                .apps_table_layout
                .column_widths
                .insert("app".into(), 520.0);
            this.sync_apps_table(cx);
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window.try_find(("apps-badge-more", chrome_row_ix)).is_none(),
            "Wide Name column should display badges directly without unnecessary +N collapse"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn apps_group_boundary_no_double_highlight_keyboard_skip_and_columns(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // 2. Click a real regular app -> TableState.selected_row syncs onto that real app row
    let (target_reg_ix, target_key) = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("proxy-group-header").is_some());
            assert!(window.try_find("regular-group-header").is_some());
            assert!(window.try_find("apps-summary-strip").is_some());
            assert!(window.try_find("apps-kind-bar").is_some());

            let col_sum: f32 = app
                .read(cx)
                .apps_table
                .read(cx)
                .delegate()
                .visible_columns
                .iter()
                .map(|(_, w)| *w)
                .sum();
            assert!(
                col_sum > 950.0,
                "Default Apps columns should expand to utilize viewport width, got sum={col_sum}"
            );

            let reg_rows = apps_regular_row_indices(&app, cx);
            let target_reg_ix = reg_rows[0];
            let target_key = match app
                .read(cx)
                .apps_table
                .read(cx)
                .delegate()
                .rows
                .get(target_reg_ix)
            {
                Some(AppsVisibleRow::Item(it)) => LogicRowKey::App(it.app.id),
                _ => panic!("expected regular app row"),
            };
            window.click(("app-row", target_reg_ix), cx);
            (target_reg_ix, target_key)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.apps_selection.is_selected(&target_key));
        assert_eq!(
            app.read(cx).apps_table.read(cx).selected_row(),
            Some(target_reg_ix)
        );
        assert!(window.try_find("apps-selection-bar").is_some());

        // 3. Click ProxyGroupHeader -> toggles collapse WITHOUT highlighting header or clearing real selection!
        window.click("proxy-group-header", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.proxy_group_collapsed);
        assert!(app.read(cx).vm.view.apps_selection.is_selected(&target_key));
        let sel_after_collapse = app.read(cx).apps_table.read(cx).selected_row();
        assert_ne!(
            sel_after_collapse,
            Some(0),
            "ProxyGroupHeader must NEVER stay selected in TableState after click (prevents double highlight)"
        );
        let expected_after_collapse = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .visible_index_for_key(&target_key);
        assert_eq!(sel_after_collapse, expected_after_collapse);

        // Expand ProxyGroupHeader back -> cursor stays on the real app, never header
        window.click("proxy-group-header", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let expected_after_expand = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(!app.read(cx).vm.view.proxy_group_collapsed);
            let expected_after_expand = app
                .read(cx)
                .apps_table
                .read(cx)
                .delegate()
                .visible_index_for_key(&target_key);
            assert_eq!(
                app.read(cx).apps_table.read(cx).selected_row(),
                expected_after_expand
            );

            // 4. Click RegularGroupHeader -> non-selectable, real selection and cursor stay untouched!
            window.click("regular-group-header", cx);
            expected_after_expand
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).apps_table.read(cx).selected_row(),
            expected_after_expand
        );

        // 5. Keyboard Up from first regular app skips RegularGroupHeader directly onto Proxy app row (index 1)
        // WITHOUT toggling proxy_group_collapsed and WITHOUT resetting to row 0!
        window.press("up", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            !app.read(cx).vm.view.proxy_group_collapsed,
            "Keyboard navigation must NEVER accidentally toggle proxy collapse"
        );
        assert_eq!(
            app.read(cx).apps_table.read(cx).selected_row(),
            Some(1),
            "Keyboard Up across RegularGroupHeader must land on Proxy app row 1 (skipping header)"
        );
        assert!(
            app.read(cx)
                .vm
                .view
                .apps_selection
                .is_selected(&LogicRowKey::App(2))
        );

        // Keyboard Down skips RegularGroupHeader cleanly back onto first regular app!
        window.press("down", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).apps_table.read(cx).selected_row(),
            expected_after_expand
        );
        assert!(app.read(cx).vm.view.apps_selection.is_selected(&target_key));

        // 6. Quick AppKind filter chip filters cleanly and "全类型" restores all apps
        window.click("ak-store", cx);
        window.render_frame(cx);
        let store_only_rows = app.read(cx).apps_table.read(cx).delegate().ordered_row_keys();
        assert_eq!(store_only_rows, vec![LogicRowKey::App(4)]);
        window.click("ak-all", cx);
        window.render_frame(cx);
        assert!(
            app.read(cx)
                .apps_table
                .read(cx)
                .delegate()
                .ordered_row_keys()
                .len()
                >= 4
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn apps_two_scope_proxy_truth_and_rule_invalidation_without_live_sub(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        Amount, AppIdentity, AppKind, AppRow, AppSegment, Availability, Bytes, EffectiveRule,
        Hello, Mutation, PROTOCOL_VERSION, Page, Permissions, Rates, RowKey, RuleFlags, Scope,
    };

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.1".into(),
        service_epoch: "epoch-proxy".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();

    // Verify Overview offers clean Scope::Proxy entry and return entry.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.overview_scope, Scope::App);
        assert!(window.try_find("ov-view-proxy-scope").is_some());
        let _ = drivers.borrow()[0].drain_commands();
        window.click("ov-view-proxy-scope", cx);
        window.render_frame(cx);
        let commands = drivers.borrow()[0].drain_commands();
        assert!(!commands.iter().any(|c| matches!(c, PipeCommand::SubscribeLive(_))));
        assert!(commands.iter().any(|c| matches!(c, PipeCommand::FetchHistoryBundle {
            for_overview: true, composition: Some(q), ..
        } if q.traffic.scope == Scope::Proxy)));
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.overview_scope, Scope::App);
    })
    .unwrap();

    // Switch to Apps -> triggers Scope::App FetchApps
    let _ = drivers.borrow()[0].drain_commands();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    let cmds = drivers.borrow()[0].drain_commands();
    let app_seq = cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchApps { query_seq, query } if query.traffic.scope == Scope::App => {
                Some(*query_seq)
            }
            _ => None,
        })
        .expect("Apps tab must issue Scope::App FetchApps first");

    let regular_row = AppRow {
        key: RowKey::App(1),
        app: AppIdentity {
            id: 1,
            display_name: "Chrome".into(),
            exe_path: Some(r"C:\Chrome\chrome.exe".into()),
            msix_key: None,
            kind: AppKind::Desktop,
        },
        rule: EffectiveRule {
            rule_id: None,
            revision: 1,
            flags: RuleFlags::default(),
        },
        running_processes: 1,
        connections: 3,
        active_last_five_seconds: true,
        rate: Some(Rates {
            rx_bytes_per_sec: 1000.0,
            tx_bytes_per_sec: 200.0,
        }),
        rate_state: Availability::Complete,
        total: Amount {
            bytes: Bytes { rx: 10_000, tx: 2_000 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        total_share: None,
        rank_share: None,
    };
    let proxy_app_scope_row = AppRow {
        key: RowKey::App(2),
        app: AppIdentity {
            id: 2,
            display_name: "Mihomo".into(),
            exe_path: Some(r"D:\mihomo.exe".into()),
            msix_key: None,
            kind: AppKind::Background,
        },
        rule: EffectiveRule {
            rule_id: Some(101),
            revision: 1,
            flags: RuleFlags {
                is_proxy_core: true,
                ..Default::default()
            },
        },
        running_processes: 1,
        connections: 5,
        active_last_five_seconds: true,
        rate: Some(Rates {
            rx_bytes_per_sec: 0.0,
            tx_bytes_per_sec: 0.0,
        }),
        rate_state: Availability::Complete,
        // Stale pre-marking Scope::App bytes: MUST NOT be shown as proxy traffic!
        total: Amount {
            bytes: Bytes { rx: 120, tx: 18 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        total_share: None,
        rank_share: None,
    };

    drivers.borrow()[0].push_event(PipeEvent::AppsLoaded {
        query_seq: app_seq,
        result: Ok(Page {
            snapshot_id: "apps-step1".into(),
            as_of_ms: 1_765_368_000_000,
            rows: vec![regular_row.clone(), proxy_app_scope_row.clone()],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();

    // Immediately after Step 1, Proxy Core MUST NOT display the 120B Scope::App row,
    // and a follow-up Scope::Proxy FetchApps must have been dispatched!
    cx.update(|cx| {
        assert!(
            app.read(cx)
                .vm
                .data
                .apps
                .iter()
                .all(|r| !(r.app.id == 2 && r.total.bytes.rx == 120)),
            "Proxy Core must NEVER display Scope::App historical bytes as proxy traffic"
        );
    });
    let step2_cmds = drivers.borrow()[0].drain_commands();
    let proxy_seq = step2_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchApps { query_seq, query }
                if query.traffic.scope == Scope::Proxy
                    && query.segment == AppSegment::ProxyCore =>
            {
                Some(*query_seq)
            }
            _ => None,
        })
        .expect("Apps must dispatch follow-up Scope::Proxy FetchApps when proxy core rows exist");

    let mut proxy_real_row = proxy_app_scope_row;
    proxy_real_row.total.bytes = Bytes {
        rx: 9_800_000,
        tx: 1_200_000,
    };
    drivers.borrow()[0].push_event(PipeEvent::AppsLoaded {
        query_seq: proxy_seq,
        result: Ok(Page {
            snapshot_id: "apps-step2".into(),
            as_of_ms: 1_765_368_000_000,
            rows: vec![proxy_real_row],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let mihomo = app
            .read(cx)
            .vm
            .data
            .apps
            .iter()
            .find(|r| r.app.id == 2)
            .expect("authentic Scope::Proxy row must be merged");
        assert_eq!(mihomo.total.bytes.rx, 9_800_000);
        assert_eq!(mihomo.total.bytes.tx, 1_200_000);
    });

    // RulesPatched(Ok) without any LiveInvalidated event must explicitly invalidate
    // Overview/History snapshots and issue FetchRules + FetchApps + Overview FetchHistoryBundle.
    let _ = drivers.borrow()[0].drain_commands();
    drivers.borrow()[0].push_event(PipeEvent::RulesPatched(Ok(Mutation {
        revision: 7,
        affected_ids: vec![2],
    })));
    cx.run_until_parked();

    let post_rule_cmds = drivers.borrow()[0].drain_commands();
    assert!(post_rule_cmds.iter().any(|c| matches!(c, PipeCommand::FetchRules)));
    assert!(post_rule_cmds.iter().any(|c| matches!(c, PipeCommand::FetchApps { .. })));
    assert!(
        post_rule_cmds
            .iter()
            .any(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. })),
        "RulesPatched must explicitly refresh Overview snapshots even without LiveInvalidated"
    );
}

#[gpui_kit::test]
fn apps_union_bind_key_frozen_wave2_and_independent_proxy_denominators(
    cx: &mut TestAppContext,
) {
    use netfacet_app::pipe_client::{PipeClientHandle, PipeCommand, PipeEvent};
    use netfacet_app::state::{DateSelection, PeriodPreset, ProportionBasis};
    use netfacet_app::views::apps_page::{AppsTableDelegate, filter_apps_for_view};
    use netfacet_protocol::*;
    use std::{cell::RefCell, rc::Rc};

    let make_app = |id: i64, name: &str, bytes: u64, flags: RuleFlags| AppRow {
        key: RowKey::App(id),
        app: AppIdentity {
            id,
            display_name: name.into(),
            exe_path: Some(format!(r"C:\Apps\{name}.exe")),
            msix_key: None,
            kind: AppKind::Desktop,
        },
        rule: EffectiveRule {
            rule_id: Some(id),
            revision: 1,
            flags,
        },
        running_processes: 1,
        connections: 2,
        active_last_five_seconds: true,
        rate: None,
        rate_state: Availability::NoData,
        total: Amount {
            bytes: Bytes { rx: bytes, tx: 0 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        total_share: None,
        rank_share: None,
    };

    let (handle, app) = open_netfacet(cx);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let callbacks = drivers.clone();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);

        // Independent proportion denominators for Regular vs Proxy Core groups.
        app.update(cx, |this, _| {
            this.vm.prefs.proportion_basis = ProportionBasis::Total;
            this.vm.data.apps = vec![
                make_app(1, "RegularNet", 50_000_000, RuleFlags::default()),
                make_app(
                    2,
                    "ExcludedBig",
                    200_000_000,
                    RuleFlags {
                        exclude_from_app_total: true,
                        ..Default::default()
                    },
                ),
                make_app(
                    3,
                    "ProxySmall",
                    64_000_000,
                    RuleFlags {
                        is_proxy_core: true,
                        ..Default::default()
                    },
                ),
                make_app(
                    4,
                    "ProxyLarge",
                    96_000_000,
                    RuleFlags {
                        is_proxy_core: true,
                        ..Default::default()
                    },
                ),
            ];
        });
        {
            let this = app.read(cx);
            let del = AppsTableDelegate::from_vm(
                &this.vm,
                netfacet_app::theme::Palette::resolve(
                    netfacet_app::theme::ThemeMode::Light,
                    netfacet_app::theme::AccentChoice::Blue,
                ),
                this.icon_cache.clone(),
            );
            assert_eq!(del.sum_total_bytes, 50_000_000);
            assert_eq!(del.proxy_sum_total_bytes, 160_000_000);
            let p_small = &this.vm.data.apps[2];
            let p_large = &this.vm.data.apps[3];
            assert!((del.proportion_bar_fraction(p_small) - 0.40).abs() < 1e-4);
            assert!((del.proportion_bar_fraction(p_large) - 0.60).abs() < 1e-4);
        }

        // Switch to LiveService mode at 2026-12-10 23:59:59 CST (just before midnight!).
        app.update(cx, |this, cx| {
            this.vm.data.mode = netfacet_app::state::BackendMode::LiveService;
            this.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                callbacks.borrow_mut().push(driver);
                pipe
            });
            this.start_live_backend(cx);
            this.apply_pipe_event(
                PipeEvent::Connected(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    service_version: "0.1.2".into(),
                    service_epoch: "apps-epoch".into(),
                    now_ms: 1_796_918_399_000, // 2026-12-10 23:59:59 +08:00
                    history_time_zone: "China Standard Time".into(),
                    permissions: Permissions {
                        read: true,
                        manage_machine: false,
                    },
                    components: vec![],
                    max_frame_bytes: 4 * 1024 * 1024,
                }),
                cx,
            );
        });
        drivers.borrow()[0].drain_commands();

        // Multi-tag rule filter (excluded + hidden) must NOT send intersection on wire,
        // preserves running & kinds, normalizes trimmed Unicode search, and unions on client.
        app.update(cx, |this, cx| {
            this.vm.query.apps_rule_filters.insert("excluded");
            this.vm.query.apps_rule_filters.insert("hidden");
            this.vm.query.apps_running_only = true;
            this.vm.query.apps_kind_filters = vec![AppKind::Desktop];
            this.vm.query.apps_search = "  Äpp  ".into();
            this.vm.query.apps_period = DateSelection::Preset(PeriodPreset::Today);
            this.switch_tab(NavTab::Apps, cx);
        });
        let (seq1, q1) = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .find_map(|c| match c {
                PipeCommand::FetchApps { query_seq, query } => Some((query_seq, query)),
                _ => None,
            })
            .expect("must send FetchApps");
        assert_eq!(q1.states.excluded, None);
        assert_eq!(q1.states.hidden, None);
        assert_eq!(q1.states.capture_disabled, None);
        assert_eq!(q1.states.running, Some(true));
        assert_eq!(q1.states.kinds, vec![AppKind::Desktop]);
        assert_eq!(q1.search, "äpp");

        // Advance clock past midnight BEFORE Wave 1 returns; Wave 2 MUST still reuse Wave 1's frozen range!
        let excl_row = make_app(
            11,
            "ÄppExcluded",
            1000,
            RuleFlags {
                exclude_from_app_total: true,
                ..Default::default()
            },
        );
        let hidden_row = make_app(
            12,
            "ÄppHidden",
            2000,
            RuleFlags {
                hide_from_ranking: true,
                ..Default::default()
            },
        );
        let proxy_row = make_app(
            13,
            "ÄppProxy",
            500,
            RuleFlags {
                is_proxy_core: true,
                exclude_from_app_total: true,
                ..Default::default()
            },
        );
        app.update(cx, |this, cx| {
            this.vm.data.now_ms += 10_000; // Cross midnight to 2026-12-11!
            this.apply_pipe_event(
                PipeEvent::AppsLoaded {
                    query_seq: seq1,
                    result: Ok(Page {
                        snapshot_id: "a1".into(),
                        as_of_ms: 1,
                        rows: vec![excl_row.clone(), hidden_row.clone(), proxy_row.clone()],
                        next_cursor: None,
                    }),
                },
                cx,
            );
            // Wave 1 truncation notice must survive Wave 2 dispatch.
            this.apply_pipe_event(
                PipeEvent::PageLimitReached {
                    query_seq: seq1,
                    kind: netfacet_app::pipe_client::PageKind::Apps,
                    retained_rows: 200,
                },
                cx,
            );
        });
        let (seq2, q2) = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .find_map(|c| match c {
                PipeCommand::FetchApps { query_seq, query } => Some((query_seq, query)),
                _ => None,
            })
            .expect("Wave 1 with proxy core must trigger Wave 2");
        assert_eq!(q2.traffic.scope, Scope::Proxy);
        assert_eq!(
            q2.totals_range, q1.totals_range,
            "Wave 2 must reuse Wave 1's frozen totals_range across midnight"
        );
        assert_eq!(q2.states, q1.states);
        assert_eq!(q2.search, q1.search);

        app.update(cx, |this, cx| {
            this.vm.data.now_ms -= 10_000; // Keep Today aligned to Wave 1 for union assertion
            this.apply_pipe_event(
                PipeEvent::AppsLoaded {
                    query_seq: seq2,
                    result: Ok(Page {
                        snapshot_id: "a2".into(),
                        as_of_ms: 2,
                        rows: vec![proxy_row.clone()],
                        next_cursor: None,
                    }),
                },
                cx,
            );
        });
        {
            let this = app.read(cx);
            let (vis_p, vis_n) = filter_apps_for_view(&this.vm);
            assert_eq!(vis_n.len(), 2, "client filter must union excluded + hidden rows");
            assert_eq!(vis_p.len(), 1);
            assert!(
                this.vm
                    .data
                    .apps_truncation_notice()
                    .as_deref()
                    .is_some_and(|s| s.contains("200")),
                "Wave 1 truncation notice must NOT be swallowed by Wave 2"
            );
        }

        // Changing period/grouping clears stale rows & KPI summary immediately until new bind key arrives.
        app.update(cx, |this, cx| {
            this.vm.query.apps_period = DateSelection::Preset(PeriodPreset::Last7Days);
            this.switch_tab(NavTab::Apps, cx);
            this.sync_apps_table(cx);
        });
        window.render_frame(cx);
        let (vis_p2, vis_n2) = filter_apps_for_view(&app.read(cx).vm);
        assert!(vis_p2.is_empty() && vis_n2.is_empty());
        assert_eq!(window.find("apps-kpi-total").label(), Some("时段净总量:—"));
    })
    .unwrap();
}
