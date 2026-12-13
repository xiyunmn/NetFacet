use std::path::PathBuf;
use gpui_kit::{AppContext, TestAppContext, test::TestWindowExt};
use netfacet_app::{pipe_client::{HistoryPartKind, JobPurpose, PipeCommand, PipeEvent, PipeTestDriver}, state::NavTab};
use netfacet_protocol::*;

fn result(id: String) -> HistoryResult {
    let zero = Amount { bytes: Bytes::default(), availability: Availability::Complete, quality_flags: 0 };
    HistoryResult {
        query_id: id.clone(), rule_revision: 0, time_zone: "UTC".into(), effective_windows: vec![], resolved_grain: Grain::Day,
        summary: HistorySummary { net: zero, captured: zero, srum: zero, excluded_bytes: Bytes::default(), hidden_bytes: Bytes::default(), covered_ms: 0, requested_ms: 0 },
        page: Page { rows: vec![], next_cursor: None, snapshot_id: id, as_of_ms: 0 },
    }
}
fn publish(driver: &PipeTestDriver, seq: u64, prefix: &str) {
    for (part, suffix) in [(HistoryPartKind::Trend, "trend"), (HistoryPartKind::Composition, "composition")] {
        driver.push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq, for_overview: false, part, result: Ok(result(format!("{prefix}-{suffix}"))),
        });
    }
}

#[gpui_kit::test]
#[cfg(windows)]
fn pending_exports_keep_their_destination_across_reentry_and_query_changes(cx: &mut TestAppContext) {
    let (handle, app, drivers) = super::open_live(cx);
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION, service_version: "0.1.0".into(), service_epoch: "exports".into(), now_ms: 0,
        history_time_zone: "UTC".into(), permissions: Permissions { read: true, manage_machine: false }, max_frame_bytes: MAX_FRAME_BYTES, components: vec![],
    }));
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        publish(&drivers.borrow()[0], app.read(cx).vm.data.history_query_seq, "first");
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        let pending = drivers.borrow()[0].drain_commands();
        app.update(cx, |app, cx| app.trigger_live_history_export_to_path(PathBuf::from("first.csv"), cx));
        assert_eq!(drivers.borrow()[0].drain_commands().iter().filter(|c| matches!(c, PipeCommand::StartHistoryExport { .. })).count(), 1);
        // Complete a different visible query before the first export has been acknowledged.
        window.click("hv-table", cx);
        window.render_frame(cx);
        let issued = drivers.borrow()[0].drain_commands();
        let (seq,part) = pending.iter().chain(issued.iter()).rev().find_map(|cmd| {
            let PipeCommand::FetchHistoryBundle { query_seq, for_overview: false, trend, composition, calendar } = cmd else {return None};
            [(HistoryPartKind::Trend,Some(trend)),(HistoryPartKind::Composition,composition.as_ref()),(HistoryPartKind::Calendar,calendar.as_ref())]
                .into_iter().find(|(_,q)| q.is_some_and(|q| q.view == HistoryView::Details))
                .map(|(part,_)| (*query_seq,part))
        }).expect("details must be requested exactly once or reused from the background fill");
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq, for_overview:false, part, result:Ok(result("second-composition".into())),
        });
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, _, cx| {
        drivers.borrow()[0].drain_commands();
        assert!(!app.read(cx).vm.data.history_loading);
        app.update(cx, |app, cx| app.trigger_live_history_export_to_path(PathBuf::from("second.csv"), cx));
        assert!(!drivers.borrow()[0].drain_commands().iter().any(|c| matches!(c, PipeCommand::StartHistoryExport { .. })));
        drivers.borrow()[0].push_event(PipeEvent::JobAccepted { purpose: JobPurpose::HistoryExport, result: Ok(JobAccepted { job_id: 901, kind: JobKind::HistoryExport }) });
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, _, cx| {
        assert_eq!(app.read(cx).vm.view.active_jobs[&901].dest_path.as_deref(), Some(std::path::Path::new("first.csv")));
        assert!(app.read(cx).vm.data.consumed_history_query_ids.contains("first-trend"));
        drivers.borrow()[0].drain_commands();
        app.update(cx, |app, cx| app.trigger_live_history_export_to_path(PathBuf::from("second.csv"), cx));
        assert!(drivers.borrow()[0].drain_commands().iter().any(|c| matches!(c, PipeCommand::StartHistoryExport { query_id, .. } if query_id == "second-composition")));
        drivers.borrow()[0].push_event(PipeEvent::JobAccepted { purpose: JobPurpose::HistoryExport, result: Ok(JobAccepted { job_id: 902, kind: JobKind::HistoryExport }) });
    }).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(app.read(cx).vm.view.active_jobs[&901].dest_path.as_deref(), Some(std::path::Path::new("first.csv")));
        assert_eq!(app.read(cx).vm.view.active_jobs[&902].dest_path.as_deref(), Some(std::path::Path::new("second.csv")));
    });
}
