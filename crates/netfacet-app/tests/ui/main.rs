//! Run one group with `cargo test -p netfacet-app --features ui-tests --test ui history::`.

mod apps;
mod connections;
mod export_request_binding;
mod history;
mod overview;
mod pie;
mod resize_edges;
mod session;
mod settings;
mod shell;
mod system;
mod waveform;

use std::{
    cell::RefCell,
    rc::Rc,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use gpui_kit::{
    AppContext, Context, Entity, InputEvent as _, Modifiers, ScrollDelta, TestAppContext,
    WindowHandle, base::Root, point, px, size, test::TestWindowExt,
};
use netfacet_app::{
    NetFacetApp,
    pipe_client::{PipeTestDriver, PipeClientHandle},
    state::{NavTab, Preferences},
    theme::{AccentChoice, ThemeMode},
    views::{
        apps_page::{AppsVisibleRow, CtxToggleExcludeFromTotal},
        history_page::build_history_dataset,
        live_canvas::WaveformRenderInput,
    },
};
use netfacet_protocol::{AppGrouping, Direction, NetworkSelection, Scope, SortField};
use netfacet_view_logic::{
    detail_state::DetailTarget,
    format::{RateUnit, SizeBase, fmt_size},
    history_nav::{Granularity, HistoryView},
    live_chart::{LiveMode, LiveSample},
    selection::RowKey as LogicRowKey,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn make_temp_dir(tag: &str) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "netfacet_test_{tag}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn open_netfacet(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<NetFacetApp>) {
    open_netfacet_with_prefs(Preferences::default(), cx)
}

fn open_netfacet_with_prefs(
    prefs: Preferences,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, Entity<NetFacetApp>) {
    cx.update(gpui_kit::init);
    let mut content = None;
    let window = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(prefs, window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    (window, content.expect("NetFacetApp mounted"))
}

fn open_netfacet_with_prefs_path(
    prefs_path: PathBuf,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, Entity<NetFacetApp>) {
    cx.update(gpui_kit::init);
    let mut content = None;
    let window = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_prefs_path(prefs_path, window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    (window, content.expect("NetFacetApp mounted"))
}

fn apps_regular_row_indices(app: &Entity<NetFacetApp>, cx: &gpui_kit::App) -> Vec<usize> {
    app.read(cx)
        .apps_table
        .read(cx)
        .delegate()
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| match row {
            AppsVisibleRow::Item(item) if !item.rule.flags.is_proxy_core => Some(i),
            _ => None,
        })
        .collect()
}

type Drivers = Rc<RefCell<Vec<PipeTestDriver>>>;

fn open_live(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<NetFacetApp>, Drivers) {
    use netfacet_app::state::BackendMode;

    cx.update(gpui_kit::init);
    let drivers: Drivers = Rc::new(RefCell::new(Vec::new()));
    let drivers_cb = drivers.clone();

    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                BackendMode::LiveService,
                false,
                window,
                cx,
            );
            app.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                drivers_cb.borrow_mut().push(driver);
                pipe
            });
            app.start_live_backend(cx);
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    (handle, content.unwrap(), drivers)
}
