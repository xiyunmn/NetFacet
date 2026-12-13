use gpui_kit::{
    Bounds, MouseDownEvent, Pixels,
    component::input::{Enter, Escape, MoveDown, MoveUp},
    deferred, point, relative,
};

use super::*;
use crate::views::ui_kit::{menu_width, search_input};

pub enum SettingsSearchAction {
    Move(i32),
    Select(usize),
    Clear,
    Dismiss,
    Open,
}

struct Match {
    section: (&'static str, &'static str),
    name: &'static str,
    rank: u8,
}

#[derive(Default)]
pub(super) struct SearchResults {
    query: String,
    matches: Vec<Match>,
    rows: HashMap<&'static str, Bounds<Pixels>>,
    field: Bounds<Pixels>,
    scroll: ScrollHandle,
}

impl SearchResults {
    pub(super) fn begin(&mut self, query: &str) {
        self.matches.clear();
        self.rows.clear();
        if self.query != query {
            query.clone_into(&mut self.query);
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
    }
}

impl SettingsScrollTracker {
    pub fn search_count(&self) -> usize {
        self.search.matches.len()
    }

    pub fn scroll_to_result(&self, index: usize) {
        self.search.scroll.scroll_to_item(index);
    }

    pub fn reveal_result(
        &mut self,
        index: usize,
        scroll: &ScrollHandle,
    ) -> Option<(&'static str, &'static str)> {
        let item = self.search.matches.get(index)?;
        let destination = (item.section.0, item.name);
        let row = self.search.rows.get(item.name)?;
        let viewport = scroll.bounds();
        let spare = (viewport.size.height - row.size.height).max(px(0.));
        let top = row.top() - viewport.top() - scroll.offset().y;
        let max = scroll.max_offset().y;
        let offset = -(top - spare / 2.).clamp(px(0.), max);
        scroll.set_offset(point(px(0.), offset));
        self.record_synced(offset.into(), max.into());
        Some(destination)
    }
}

fn match_rank(query: &str, section: &str, name: &str, aliases: &str) -> Option<u8> {
    let name = name.to_ascii_lowercase();
    if name == query {
        return Some(0);
    }
    let mut rank = 1;
    for term in query.split_whitespace() {
        let score = if name.starts_with(term) {
            1
        } else if name.contains(term) {
            2
        } else if aliases.contains(term) {
            3
        } else if section.contains(term) {
            4
        } else {
            return None;
        };
        rank = rank.max(score);
    }
    Some(rank)
}

impl<V: 'static> SettingsBuildCtx<'_, V> {
    pub(super) fn track_row(
        &self,
        name: &'static str,
        aliases: &'static str,
        row: gpui_kit::Div,
    ) -> gpui_kit::Div {
        let row = row.when(self.vm.view.settings_highlight == Some(name), |row| {
            row.bg(self.pal.accent_soft).border_color(self.pal.accent)
        });
        if self.kw.is_empty() {
            return row;
        }
        let Some(rank) = match_rank(self.kw, self.section.1, name, aliases) else {
            return row;
        };
        let tracker = self.tracker.clone();
        tracker.borrow_mut().search.matches.push(Match {
            section: self.section,
            name,
            rank,
        });
        row.on_prepaint(move |bounds, _, _| {
            tracker.borrow_mut().search.rows.insert(name, bounds);
        })
    }
}

pub(super) fn render<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    input: &Entity<InputState>,
    cx: &mut Context<V>,
) -> AnyElement {
    let open = ctx.handlers.on_search.clone();
    let field = div()
        .relative()
        .w(menu_width::suggestions())
        .min_w_0()
        .child(search_input(input, "settings-search").w_full())
        .when(
            ctx.kw.is_empty() && !ctx.vm.view.settings_search.trim().is_empty(),
            |field| {
                let reopen = open.clone();
                field
                    .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        open(this, SettingsSearchAction::Open, window, cx);
                    }))
                    .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
                        cx.stop_propagation();
                        reopen(this, SettingsSearchAction::Open, window, cx);
                    }))
            },
        );
    if ctx.kw.is_empty() {
        return field.into_any_element();
    }

    let pal = ctx.pal;
    let tracker = ctx.tracker.clone();
    let mut state = tracker.borrow_mut();
    let search = &mut state.search;
    search.matches.sort_by_key(|item| item.rank);
    let count = search.matches.len();
    let index = ctx
        .vm
        .view
        .settings_search_index
        .min(count.saturating_sub(1));
    let outside = tracker.clone();
    let dismiss = ctx.handlers.on_search.clone();
    let popup = div()
        .id("settings-results")
        .test_support()
        .absolute()
        .top(relative(1.))
        .left_0()
        .mt_1()
        .w_full()
        .p_1()
        .bg(pal.bg_card)
        .rounded(px(8.))
        .border_1()
        .border_color(pal.border)
        .shadow_lg()
        .occlude()
        .capture_any_mouse_down(|_, window, _| window.prevent_default())
        .on_mouse_down_out(
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if !outside.borrow().search.field.contains(&event.position) {
                    dismiss(this, SettingsSearchAction::Dismiss, window, cx);
                }
            }),
        )
        .when(count == 0, |popup| {
            popup.child(
                div()
                    .id("settings-empty")
                    .test_support()
                    .px_3()
                    .py_3()
                    .text_size(TypeToken::Body.rem())
                    .text_color(pal.text_2)
                    .child("未找到匹配的设置项"),
            )
        })
        .when(count > 0, |popup| {
            let list = v_flex()
                .id("settings-result-list")
                .max_h(px(318.))
                .overflow_y_scroll()
                .track_scroll(&search.scroll)
                .children(search.matches.iter().enumerate().map(|(ix, item)| {
                    let select = ctx.handlers.on_search.clone();
                    h_flex()
                        .id(("settings-result", ix))
                        .test_support()
                        .aria_label(item.name)
                        .flex_shrink_0()
                        .items_center()
                        .rounded(px(6.))
                        .gap_2p5()
                        .px_3()
                        .py_1p5()
                        .cursor_pointer()
                        .when(ix == index, |row| row.bg(pal.accent_soft))
                        .hover(move |row| row.bg(pal.bg_hover))
                        .child(ui_icon(
                            settings_anchor_icon(item.section.0),
                            16.,
                            if ix == index {
                                pal.accent_text
                            } else {
                                pal.text_3
                            },
                        ))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(TypeToken::Body.rem())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(pal.text_1)
                                        .child(item.name),
                                )
                                .child(
                                    div()
                                        .text_size(TypeToken::Meta.rem())
                                        .text_color(pal.text_3)
                                        .child(format!("设置  ›  {}", item.section.1)),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            select(this, SettingsSearchAction::Select(ix), window, cx);
                        }))
                }));
            popup.child(
                div()
                    .relative()
                    .child(list)
                    .vertical_scrollbar(&search.scroll),
            )
        });
    drop(state);
    let input = input.clone();
    let send = ctx.handlers.on_search.clone();
    let on_key = move |this: &mut V, action, window: &mut Window, cx: &mut Context<V>| {
        if input.read(cx).is_composing() {
            return;
        }
        cx.stop_propagation();
        send(this, action, window, cx);
    };
    let on_up = on_key.clone();
    let on_down = on_key.clone();
    let confirm = on_key.clone();
    field
        .on_prepaint(move |bounds, _, _| tracker.borrow_mut().search.field = bounds)
        .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
            on_up(this, SettingsSearchAction::Move(-1), window, cx);
        }))
        .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
            on_down(this, SettingsSearchAction::Move(1), window, cx);
        }))
        .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
            if count > 0 {
                confirm(this, SettingsSearchAction::Select(index), window, cx);
            }
        }))
        .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
            on_key(this, SettingsSearchAction::Clear, window, cx);
        }))
        .child(deferred(popup).with_priority(5))
        .into_any_element()
}
