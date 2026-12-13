//! Send the same history requests through the real reader and the demo backend.
//! Each side owns its cursors and totals. The service fixture uses a temporary SQLite file.
use super::isolated;
use crate::{dispatch, framing, storage::RequestControl};
use netfacet_protocol::*;
use netfacet_view_logic::mock_backend::MockBackend;

fn history() -> HistoryQuery {
    HistoryQuery {
        traffic: TrafficFilter {
            scope: Scope::App,
            networks: NetworkSelection::AllEligible {},
            app_ids: vec![],
            direction: Direction::Total,
        },
        range: TimeRange {
            start_ms: 0,
            end_ms: 7_200_000,
        },
        daily_hours: None,
        source: DataSource::Captured,
        view: HistoryView::Trend,
        grain: Grain::Hour,
        group_by: GroupBy::App,
        week_start: WeekStart::Monday,
        top_n: None,
        sort: vec![],
        page: PageRequest {
            limit: 1,
            cursor: None,
        },
    }
}

fn with_backends(check: impl Fn(&mut dyn FnMut(Request) -> Result<Reply, ErrorCode>)) {
    let mut request_id = 0;
    let mut message = |request| {
        request_id += 1;
        ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            request,
        }
    };
    isolated(|state| {
        let reader = Permissions {
            read: true,
            manage_machine: false,
        };
        check(&mut |request| {
            let payload = serde_json::to_vec(&message(request)).unwrap();
            let decoded = framing::decode(&payload).map_err(|e| e.code)?;
            dispatch::execute(
                state,
                1,
                decoded.request,
                &reader,
                RequestControl::default(),
            )
            .map_err(|e| e.code)
        });
    });
    let mut demo = MockBackend::new(false);
    check(&mut |request| match demo.handle(message(request)) {
        ServerMessage::Response {
            outcome: Outcome::Ok(reply),
            ..
        } => Ok(reply),
        ServerMessage::Response {
            outcome: Outcome::Error(e),
            ..
        } => Err(e.code),
        _ => panic!("expected a history response"),
    });
}

#[test]
fn rejects_invalid_ranges_filters_sources_and_cursors() {
    with_backends(|send| {
        let mut query = history();
        query.range.end_ms = query.range.start_ms;
        assert_eq!(
            send(Request::HistoryQuery(query)),
            Err(ErrorCode::InvalidArgument)
        );
        let mut query = history();
        query.traffic.app_ids.push(0);
        assert_eq!(
            send(Request::HistoryQuery(query)),
            Err(ErrorCode::InvalidArgument)
        );
        let mut query = history();
        query.page.limit = 0;
        assert_eq!(
            send(Request::HistoryQuery(query)),
            Err(ErrorCode::InvalidArgument)
        );
        let mut query = history();
        query.traffic.scope = Scope::Physical;
        query.source = DataSource::Srum;
        assert_eq!(
            send(Request::HistoryQuery(query)),
            Err(ErrorCode::UnsupportedSourceForScope)
        );
        for (cursor, code) in [
            ("invalid", ErrorCode::InvalidArgument),
            ("missing:1", ErrorCode::QueryExpired),
        ] {
            let mut query = history();
            query.page.cursor = Some(cursor.into());
            assert_eq!(send(Request::HistoryQuery(query)), Err(code));
        }
    });
}

#[test]
fn pages_preserve_snapshot_and_summary_until_the_last_row() {
    with_backends(|send| {
        let mut query = history();
        let Reply::History(first) = send(Request::HistoryQuery(query.clone())).unwrap() else {
            panic!()
        };
        assert_eq!(first.page.rows.len(), 1);
        assert!(!first.query_id.is_empty());
        assert_eq!(first.query_id, first.page.snapshot_id);
        query.page.cursor = Some(first.page.next_cursor.unwrap());
        let mut changed = query.clone();
        changed.traffic.direction = Direction::Upload;
        assert_eq!(
            send(Request::HistoryQuery(changed)),
            Err(ErrorCode::QueryExpired)
        );
        let Reply::History(last) = send(Request::HistoryQuery(query)).unwrap() else {
            panic!()
        };
        assert_eq!(last.query_id, first.query_id);
        assert_eq!(last.page.snapshot_id, first.page.snapshot_id);
        assert_eq!(last.summary, first.summary);
        assert_eq!(last.page.rows.len(), 1);
        assert_ne!(first.page.rows, last.page.rows);
        assert!(last.page.next_cursor.is_none());
    });
}

#[test]
fn release_invalidates_the_cursor_and_frees_a_reader_slot() {
    with_backends(|send| {
        let mut query = history();
        let Reply::History(first) = send(Request::HistoryQuery(query.clone())).unwrap() else {
            panic!()
        };
        send(Request::HistoryQuery(query.clone())).unwrap();
        assert_eq!(
            send(Request::HistoryQuery(query.clone())),
            Err(ErrorCode::Busy)
        );
        let release = Request::PaginationRelease {
            target: PaginationTarget::History {
                query_id: first.query_id,
            },
        };
        assert_eq!(send(release.clone()), Ok(Reply::Ack));
        assert_eq!(send(release), Ok(Reply::Ack));
        query.page.cursor = Some(first.page.next_cursor.unwrap());
        assert_eq!(
            send(Request::HistoryQuery(query)),
            Err(ErrorCode::QueryExpired)
        );
        send(Request::HistoryQuery(history())).unwrap();
    });
}
