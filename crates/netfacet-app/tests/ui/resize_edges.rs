use gpui_kit::{
    AppContext, Context, MouseButton, TestAppContext, base::Root, point, px, size,
    test::{TestEventExt, TestWindowExt},
};
use netfacet_app::{NetFacetApp, state::{OverviewLayoutPrefs, Preferences}};

#[gpui_kit::test]
fn overview_resize_preserves_opposite_edges_and_cancels_preview(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut mounted = None;
    let handle = cx.open_window(size(px(1280.), px(900.)), |window, cx: &mut Context<Root>| {
        let app = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        mounted = Some(app.clone());
        Root::new(app, window, cx)
    });
    let app = mounted.unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ov-resize-l-live").is_none());
        window.click("ov-edit-layout", cx);
        window.render_frame(cx);
        for suffix in ["l", "w", "t", "h", "tl", "tr", "bl", "corner"] {
            let id = format!("ov-resize-{suffix}-trend");
            assert!(window.try_find(gpui_kit::SharedString::from(id.clone())).is_some(), "missing {id}");
        }
        let column = window.find("ov-charts-layout").bounds().size.width / 12.;
        let original = window.find("ov-widget-trend").bounds();
        let start = window.find("ov-resize-tl-trend").bounds().center();
        let target = point(start.x - column * 2., start.y + px(30.));
        window.pointer_down(start, MouseButton::Left, cx);
        window.pointer_move(target, Some(MouseButton::Left), cx);
        window.render_frame(cx);
        let preview = window.find("ov-widget-trend").bounds();
        assert!((preview.origin.x - original.origin.x + column * 2.).abs() <= px(1.));
        assert!((preview.origin.y - original.origin.y - px(30.)).abs() <= px(1.));
        assert!((preview.right() - original.right()).abs() <= px(1.));
        assert!((preview.bottom() - original.bottom()).abs() <= px(1.));
        let live = window.find("ov-widget-live").bounds();
        assert!((live.right() - preview.origin.x).abs() <= px(1.));
        assert!((live.bottom() - original.bottom()).abs() <= px(1.));
        assert!(app.read(cx).vm.prefs.overview_widgets.is_default());
        window.press("escape", cx);
        window.pointer_up(target, MouseButton::Left, cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.overview_edit_drag.is_none());
        assert_eq!(window.find("ov-widget-trend").bounds(), original);
        assert!(app.read(cx).vm.prefs.overview_widgets.is_default());

        let left = window.find("ov-resize-l-trend").bounds().center();
        let split = point(left.x - column * 2., left.y);
        window.drag(left, split, cx);
        window.render_frame(cx);
        let widgets = &app.read(cx).vm.prefs.overview_widgets.widgets;
        assert_eq!((widgets[1].col_span, widgets[2].col_span), (6, 6));
        let first = window.find("ov-widget-live").bounds();
        let edge = window.find("ov-resize-l-live").bounds().center();
        window.drag(edge, point(edge.x + column, edge.y), cx);
        window.render_frame(cx);
        let inset = window.find("ov-widget-live").bounds();
        assert!((inset.origin.x - first.origin.x - column).abs() <= px(1.));
        assert!((inset.right() - first.right()).abs() <= px(1.));
        assert_eq!(app.read(cx).vm.prefs.overview_widgets.widgets[1].inset_cols, 1);
        let kpi = window.find("ov-widget-kpi").bounds();
        let top = window.find("ov-resize-t-kpi").bounds().center();
        window.drag(top, point(top.x, top.y + px(40.)), cx);
        window.render_frame(cx);
        let shifted = window.find("ov-widget-kpi").bounds();
        assert_eq!(shifted.origin.y, kpi.origin.y + px(12.));
        assert_eq!(shifted.bottom(), kpi.bottom());
        let layout = &app.read(cx).vm.prefs.overview_widgets;
        let encoded = serde_json::to_string(layout).unwrap();
        let decoded: OverviewLayoutPrefs = serde_json::from_str(&encoded).unwrap();
        assert_eq!(&decoded.normalized(), layout);
        window.click("ov-reset-layout", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.prefs.overview_widgets.is_default());
        let top = window.find("ov-resize-t-trend").bounds().center();
        window.drag(top, point(top.x, top.y - px(50.)), cx);
        window.render_frame(cx);
        let expanded = window.find("ov-widget-trend").bounds();
        assert_eq!(expanded.origin.y, original.origin.y - px(12.));
        assert_eq!(expanded.bottom(), original.bottom());
        assert_eq!(app.read(cx).vm.prefs.overview_widgets.widgets[0].height_px, 64.);
    }).unwrap();
}
