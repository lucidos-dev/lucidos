use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};
use chrono::TimeZone;
use serde_json::json;
use uuid::Uuid;

async fn insert_event(pool: &PgPool, id: Uuid, event_type: &str, created: DateTime<Utc>) {
    sqlx::query("INSERT INTO events (id, event_type, payload, created) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(event_type)
        .bind(json!({ "summary": "fixture" }))
        .bind(created)
        .execute(pool)
        .await
        .expect("insert event");
}

async fn insert_event_with_payload(
    pool: &PgPool,
    id: Uuid,
    event_type: &str,
    created: DateTime<Utc>,
    payload: serde_json::Value,
) {
    sqlx::query("INSERT INTO events (id, event_type, payload, created) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(event_type)
        .bind(payload)
        .bind(created)
        .execute(pool)
        .await
        .expect("insert event with payload");
}

async fn insert_thread_event(
    pool: &PgPool,
    id: Uuid,
    event_type: &str,
    created: DateTime<Utc>,
    thread_id: Uuid,
) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, created, thread_id) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(event_type)
    .bind(json!({ "summary": "fixture" }))
    .bind(created)
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert thread event");
}

#[tokio::test]
async fn query_events_before_cursor_returns_strictly_older_events_at_same_timestamp() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let mut ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
    ids.sort();

    for id in &ids {
        insert_event(&pool, *id, "PageBoundaryTest", ts).await;
    }

    let result = store
        .query_events_paged(
            EventQueryFilters {
                event_type: Some("PageBoundaryTest"),
                before_event_id: Some(ids[2]),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed");

    let events = match result {
        QueryEventsResult::Events(e) => e,
        QueryEventsResult::CursorNotFound => panic!("cursor must exist"),
    };

    let returned: Vec<Uuid> = events.iter().map(|e| e.id).collect();
    assert_eq!(
        returned,
        vec![ids[1], ids[0]],
        "expected strictly-older events in DESC (created, id) order"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn query_events_after_cursor_returns_strictly_newer_events_at_same_timestamp() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let mut ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
    ids.sort();

    for id in &ids {
        insert_event(&pool, *id, "AfterCursorTest", ts).await;
    }

    let result = store
        .query_events_paged(
            EventQueryFilters {
                event_type: Some("AfterCursorTest"),
                after_event_id: Some(ids[2]),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed");

    let events = match result {
        QueryEventsResult::Events(e) => e,
        QueryEventsResult::CursorNotFound => panic!("cursor must exist"),
    };

    let returned: Vec<Uuid> = events.iter().map(|e| e.id).collect();
    assert_eq!(
        returned,
        vec![ids[4], ids[3]],
        "expected strictly-newer events in DESC (created, id) order"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn query_events_pages_with_before_cursor_no_overlap() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let mut ids = Vec::new();
    for i in 0..7 {
        let id = Uuid::new_v4();
        ids.push(id);
        insert_event(
            &pool,
            id,
            "PagingTest",
            Utc.timestamp_opt(1_700_000_000 + i, 0).unwrap(),
        )
        .await;
    }

    async fn page(store: &EventStore, before: Option<Uuid>, limit: i64) -> Vec<Uuid> {
        match store
            .query_events_paged(
                EventQueryFilters {
                    event_type: Some("PagingTest"),
                    before_event_id: before,
                    ..Default::default()
                },
                limit,
            )
            .await
            .expect("query_events")
        {
            QueryEventsResult::Events(e) => e.into_iter().map(|r| r.id).collect(),
            QueryEventsResult::CursorNotFound => panic!("cursor must exist"),
        }
    }

    let page1 = page(&store, None, 3).await;
    assert_eq!(page1, vec![ids[6], ids[5], ids[4]], "page 1");

    let page2 = page(&store, Some(*page1.last().unwrap()), 3).await;
    assert_eq!(page2, vec![ids[3], ids[2], ids[1]], "page 2");

    let page3 = page(&store, Some(*page2.last().unwrap()), 3).await;
    assert_eq!(page3, vec![ids[0]], "page 3");

    let mut all: Vec<Uuid> = page1.into_iter().chain(page2).chain(page3).collect();
    let total = all.len();
    all.sort();
    all.dedup();
    assert_eq!(total, 7, "must visit every event exactly once");
    assert_eq!(all.len(), total, "no duplicates across pages");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn query_events_returns_cursor_not_found_when_uuid_missing() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    insert_event(
        &pool,
        Uuid::new_v4(),
        "Existing",
        Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
    )
    .await;

    let bogus = Uuid::new_v4();

    let before_result = store
        .query_events_paged(
            EventQueryFilters {
                before_event_id: Some(bogus),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed");
    assert!(matches!(before_result, QueryEventsResult::CursorNotFound));

    let after_result = store
        .query_events_paged(
            EventQueryFilters {
                after_event_id: Some(bogus),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed");
    assert!(matches!(after_result, QueryEventsResult::CursorNotFound));

    teardown_test_db(&db).await;
}

#[test]
fn event_query_sql_uses_active_predicates_and_per_type_limits() {
    fn sql(
        filters: &EventQueryFilters<'_>,
        before: Option<EventCursor>,
        after: Option<EventCursor>,
    ) -> Option<String> {
        build_event_query(filters, before, after, 10, None).map(|query| query.sql().to_owned())
    }
    let cursor = (DateTime::UNIX_EPOCH, Uuid::nil());
    let single = EventQueryFilters {
        event_type: Some("A"),
        ..Default::default()
    };
    assert_eq!(
        sql(&single, Some(cursor), Some(cursor)).unwrap(),
        "SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type = $1 AND (created, id) < ($2, $3) AND (created, id) > ($4, $5) \
         ORDER BY created DESC, id DESC LIMIT $6"
    );
    let multi = EventQueryFilters {
        event_types: Some(&["A", "B"]),
        ..Default::default()
    };
    assert_eq!(
        sql(&multi, None, None).unwrap(),
        "SELECT e.* FROM unnest($1::text[]) AS t(event_type) CROSS JOIN LATERAL \
         (SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type = t.event_type ORDER BY created DESC, id DESC LIMIT $2) e \
         ORDER BY created DESC, id DESC LIMIT $3"
    );
    assert_eq!(
        sql(
            &EventQueryFilters {
                after_sequence: Some(1),
                ..multi
            },
            Some(cursor),
            None
        )
        .unwrap(),
        "SELECT e.* FROM unnest($1::text[]) AS t(event_type) CROSS JOIN LATERAL \
         (SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type = t.event_type AND (created, id) < ($2, $3) AND sequence > $4 \
         ORDER BY created DESC, id DESC LIMIT $5) e ORDER BY created DESC, id DESC LIMIT $6"
    );
    assert_eq!(
        sql(
            &EventQueryFilters {
                thread_ids: Some(&[Uuid::nil()]),
                ..multi
            },
            Some(cursor),
            None
        )
        .unwrap(),
        "SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type = ANY($1) AND (created, id) < ($2, $3) AND thread_id = ANY($4) \
         ORDER BY created DESC, id DESC LIMIT $5"
    );
    assert_eq!(
        sql(
            &EventQueryFilters {
                event_id: Some(Uuid::nil()),
                ..multi
            },
            None,
            None
        )
        .unwrap(),
        "SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type = ANY($1) AND id = $2 ORDER BY created DESC, id DESC LIMIT $3"
    );
    assert_eq!(
        sql(&EventQueryFilters::default(), None, None).unwrap(),
        "SELECT id, event_type, payload, created, thread_id, sequence FROM events \
         WHERE event_type <> ALL($1) ORDER BY created DESC, id DESC LIMIT $2"
    );
    let excluded = EventQueryFilters {
        event_types: Some(ThreadEvent::SIDE_QUESTION_EVENT_TYPES),
        ..Default::default()
    };
    assert_eq!(sql(&excluded, None, None), None);
}

async fn page_ids(store: &EventStore, filters: EventQueryFilters<'_>, limit: i64) -> Vec<Uuid> {
    let QueryEventsResult::Events(rows) = store.query_events_paged(filters, limit).await.unwrap()
    else {
        panic!("fixture cursor must exist");
    };
    rows.into_iter().map(|row| row.id).collect()
}

#[tokio::test]
async fn query_events_filters_match_reference() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let side = ThreadEvent::SIDE_QUESTION_EVENT_TYPES[0];
    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let (mine, other, third) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let types = ["FilterA", "FilterB", "FilterA", side, "FilterC", "FilterB"];
    let mut rows = Vec::new();
    for (i, event_type) in types.into_iter().enumerate() {
        let id = Uuid::from_u128(i as u128 + 1);
        let created = ts + chrono::Duration::seconds((i / 2) as i64);
        match [
            Some(mine),
            Some(other),
            None,
            Some(mine),
            Some(third),
            Some(mine),
        ][i]
        {
            Some(thread_id) => insert_thread_event(&pool, id, event_type, created, thread_id).await,
            None => insert_event(&pool, id, event_type, created).await,
        }
        rows.push(store.get_event_by_id(id).await.unwrap().unwrap());
    }
    let both = ["FilterA", side, "FilterB", "FilterA"];
    let threads = [mine, third];
    let defaults = EventQueryFilters::default();
    let cases = [
        defaults,
        EventQueryFilters {
            event_type: Some("FilterA"),
            ..defaults
        },
        EventQueryFilters {
            event_type: Some(side),
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&[side, side]),
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&[]),
            event_type: Some("FilterA"),
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&both),
            event_type: Some("FilterC"),
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&["FilterA", "FilterA"]),
            ..defaults
        },
        EventQueryFilters {
            since: Some(ts),
            until: Some(rows[4].created),
            ..defaults
        },
        EventQueryFilters {
            thread_id: Some(mine),
            ..defaults
        },
        EventQueryFilters {
            thread_ids: Some(&[]),
            thread_id: Some(mine),
            ..defaults
        },
        EventQueryFilters {
            thread_ids: Some(&threads),
            thread_id: Some(other),
            ..defaults
        },
        EventQueryFilters {
            event_id: Some(rows[2].id),
            event_types: Some(&both),
            ..defaults
        },
        EventQueryFilters {
            event_id: Some(rows[4].id),
            event_types: Some(&both),
            ..defaults
        },
        EventQueryFilters {
            after_sequence: rows[2].sequence,
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&both),
            since: Some(ts),
            until: Some(rows[5].created + chrono::Duration::seconds(1)),
            before_event_id: Some(rows[5].id),
            after_event_id: Some(rows[0].id),
            after_sequence: rows[0].sequence,
            ..defaults
        },
        EventQueryFilters {
            event_types: Some(&both),
            thread_ids: Some(&threads),
            thread_id: Some(other),
            before_event_id: Some(rows[4].id),
            after_event_id: Some(rows[0].id),
            ..defaults
        },
    ];
    let cursor = |id| {
        let row = rows.iter().find(|row| row.id == id).unwrap();
        (row.created, row.id)
    };
    for filters in cases {
        let mut expected: Vec<_> = rows
            .iter()
            .filter(|row| {
                let key = (row.created, row.id);
                let name = row.event_type.as_str();
                !ThreadEvent::SIDE_QUESTION_EVENT_TYPES.contains(&name)
                    && filters.event_types.map_or_else(
                        || filters.event_type.is_none_or(|wanted| wanted == name),
                        |wanted| wanted.contains(&name),
                    )
                    && filters.thread_ids.map_or_else(
                        || {
                            filters
                                .thread_id
                                .is_none_or(|wanted| row.thread_id == Some(wanted))
                        },
                        |wanted| row.thread_id.is_some_and(|id| wanted.contains(&id)),
                    )
                    && filters.event_id.is_none_or(|id| row.id == id)
                    && filters.since.is_none_or(|since| row.created > since)
                    && filters.until.is_none_or(|until| row.created < until)
                    && filters.before_event_id.is_none_or(|id| key < cursor(id))
                    && filters.after_event_id.is_none_or(|id| key > cursor(id))
                    && filters
                        .after_sequence
                        .is_none_or(|floor| row.sequence.is_some_and(|seq| seq > floor))
            })
            .map(|row| (row.created, row.id))
            .collect();
        expected.sort_unstable_by(|a, b| b.cmp(a));
        for limit in [1, 20] {
            let ids: Vec<_> = expected.iter().take(limit).map(|&(_, id)| id).collect();
            assert_eq!(
                page_ids(&store, filters, limit as i64).await,
                ids,
                "{filters:?}"
            );
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn query_events_pages_timestamp_ties_with_both_cursors() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let types = ["TieA", "TieB"];
    let ids: Vec<_> = (1..=12).map(Uuid::from_u128).collect();
    for (i, &id) in ids.iter().enumerate() {
        insert_event(&pool, id, types[i % types.len()], ts).await;
    }

    for (wanted, base) in [
        (
            &types[..1],
            (0..ids.len())
                .step_by(2)
                .map(|i| ids[i])
                .collect::<Vec<_>>(),
        ),
        (&types[..], ids.clone()),
    ] {
        for limit in [1, 2] {
            for floor in [None, Some(ids[3])] {
                let expected: Vec<_> = base
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&id| floor.is_none_or(|f| id > f))
                    .collect();
                let mut before = None;
                for chunk in expected.chunks(limit) {
                    let page = page_ids(
                        &store,
                        EventQueryFilters {
                            event_types: Some(wanted),
                            before_event_id: before,
                            after_event_id: floor,
                            ..Default::default()
                        },
                        limit as i64,
                    )
                    .await;
                    assert_eq!(page, chunk);
                    before = page.last().copied();
                }
                assert!(page_ids(
                    &store,
                    EventQueryFilters {
                        event_types: Some(wanted),
                        before_event_id: before,
                        after_event_id: floor,
                        ..Default::default()
                    },
                    limit as i64
                )
                .await
                .is_empty());
            }
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn count_events_with_type_filter_returns_matching_count_and_byte_total() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let payload = json!({ "summary": "x".repeat(100) });
    for _ in 0..3 {
        insert_event_with_payload(&pool, Uuid::new_v4(), "Matching", ts, payload.clone()).await;
    }
    insert_event_with_payload(&pool, Uuid::new_v4(), "Other", ts, payload.clone()).await;

    let (count, byte_total) = store
        .count_events(Some("Matching"), None, None, None)
        .await
        .expect("count_events");
    assert_eq!(count, 3, "only the 3 Matching rows count");
    assert!(
        byte_total > 0,
        "byte_total must be > 0 for non-empty payload"
    );
    assert_eq!(byte_total % 3, 0, "even split across 3 identical payloads");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn count_events_returns_zero_bytes_when_no_matches() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let (count, byte_total) = store
        .count_events(Some("Nonexistent"), None, None, None)
        .await
        .expect("count_events");
    assert_eq!(count, 0);
    assert_eq!(byte_total, 0);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn count_events_by_type_returns_breakdown_sorted_by_count_desc() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let payload = json!({ "summary": "fixture" });
    for _ in 0..5 {
        insert_event_with_payload(&pool, Uuid::new_v4(), "Noisy", ts, payload.clone()).await;
    }
    for _ in 0..2 {
        insert_event_with_payload(&pool, Uuid::new_v4(), "Quiet", ts, payload.clone()).await;
    }
    insert_event_with_payload(&pool, Uuid::new_v4(), "Singleton", ts, payload.clone()).await;

    let rows = store
        .count_events_by_type(None, None, None)
        .await
        .expect("count_events_by_type");

    let types: Vec<&str> = rows.iter().map(|(t, _, _)| t.as_str()).collect();
    let counts: Vec<i64> = rows.iter().map(|(_, c, _)| *c).collect();
    assert_eq!(
        types,
        vec!["Noisy", "Quiet", "Singleton"],
        "count desc order"
    );
    assert_eq!(counts, vec![5, 2, 1]);
    for (_, _, byte_total) in &rows {
        assert!(*byte_total > 0, "byte_total per type must be > 0");
    }

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn count_events_with_thread_filter_counts_only_that_thread() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
    for _ in 0..2 {
        insert_thread_event(&pool, Uuid::new_v4(), "Counted", ts, mine).await;
    }
    insert_thread_event(&pool, Uuid::new_v4(), "Counted", ts, other).await;
    insert_thread_event(&pool, Uuid::new_v4(), "OnlyMine", ts, mine).await;
    insert_thread_event(&pool, Uuid::new_v4(), "OnlyOther", ts, other).await;

    let (scoped, _) = store
        .count_events(Some("Counted"), None, None, Some(mine))
        .await
        .expect("scoped count");
    assert_eq!(scoped, 2, "only this thread's Counted rows");
    let (unscoped, _) = store
        .count_events(Some("Counted"), None, None, None)
        .await
        .expect("unscoped count");
    assert_eq!(unscoped, 3, "no thread_id is the workspace-wide count");

    let rows = store
        .count_events_by_type(None, None, Some(mine))
        .await
        .expect("scoped breakdown");
    let breakdown: Vec<(&str, i64)> = rows.iter().map(|(t, c, _)| (t.as_str(), *c)).collect();
    assert_eq!(breakdown, vec![("Counted", 2), ("OnlyMine", 1)]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn count_events_respects_since_until_window() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let payload = json!({ "summary": "fixture" });
    let t0 = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let t1 = Utc.timestamp_opt(1_700_001_000, 0).unwrap();
    let t2 = Utc.timestamp_opt(1_700_002_000, 0).unwrap();

    insert_event_with_payload(&pool, Uuid::new_v4(), "Windowed", t0, payload.clone()).await;
    insert_event_with_payload(&pool, Uuid::new_v4(), "Windowed", t1, payload.clone()).await;
    insert_event_with_payload(&pool, Uuid::new_v4(), "Windowed", t2, payload.clone()).await;

    let (count, _) = store
        .count_events(Some("Windowed"), Some(t0), None, None)
        .await
        .expect("count_events with since");
    assert_eq!(count, 2, "since is strictly greater than");

    let (count, _) = store
        .count_events(Some("Windowed"), None, Some(t2), None)
        .await
        .expect("count_events with until");
    assert_eq!(count, 2, "until is strictly less than");

    let (count, _) = store
        .count_events(Some("Windowed"), Some(t0), Some(t2), None)
        .await
        .expect("count_events with since+until");
    assert_eq!(count, 1, "open interval excludes both endpoints");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn query_events_can_be_restricted_to_one_thread() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_500, 0).unwrap();
    let wanted = Uuid::new_v4();
    let other = Uuid::new_v4();
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();
    insert_thread_event(&pool, mine, "ThreadFilterTest", ts, wanted).await;
    insert_thread_event(&pool, theirs, "ThreadFilterTest", ts, other).await;

    let got = match store
        .query_events_paged(
            EventQueryFilters {
                event_type: Some("ThreadFilterTest"),
                thread_id: Some(wanted),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed")
    {
        QueryEventsResult::Events(e) => e,
        QueryEventsResult::CursorNotFound => panic!("no cursor was passed"),
    };

    assert_eq!(got.len(), 1, "only the named thread's row");
    assert_eq!(got[0].id, mine);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn omitting_the_thread_filter_returns_every_thread() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_600, 0).unwrap();
    insert_thread_event(
        &pool,
        Uuid::new_v4(),
        "ThreadFilterOmitted",
        ts,
        Uuid::new_v4(),
    )
    .await;
    insert_thread_event(
        &pool,
        Uuid::new_v4(),
        "ThreadFilterOmitted",
        ts,
        Uuid::new_v4(),
    )
    .await;
    insert_event(&pool, Uuid::new_v4(), "ThreadFilterOmitted", ts).await;

    let got = match store
        .query_events_paged(
            EventQueryFilters {
                event_type: Some("ThreadFilterOmitted"),
                ..Default::default()
            },
            10,
        )
        .await
        .expect("query_events_paged should succeed")
    {
        QueryEventsResult::Events(e) => e,
        QueryEventsResult::CursorNotFound => panic!("no cursor was passed"),
    };

    assert_eq!(got.len(), 3, "two threaded rows plus the unthreaded one");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn distinct_event_types_matches_select_distinct() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let ts = Utc.timestamp_opt(1_700_000_700, 0).unwrap();
    let fixture = [
        "Zebra",
        "Alpha",
        "Alpha",
        "AlphaBeta",
        "Alpha",
        "Mid",
        "Mid",
        "Zebra",
    ];
    for name in fixture {
        insert_event(&pool, Uuid::new_v4(), name, ts).await;
    }

    let loose = store
        .distinct_event_types()
        .await
        .expect("distinct_event_types");

    let naive: Vec<String> = sqlx::query_as::<_, (String,)>(
        "SELECT DISTINCT event_type FROM events ORDER BY event_type",
    )
    .fetch_all(&pool)
    .await
    .expect("select distinct")
    .into_iter()
    .map(|r| r.0)
    .collect();

    assert_eq!(loose, naive, "loose index scan must equal SELECT DISTINCT");
    assert_eq!(
        loose,
        vec!["Alpha", "AlphaBeta", "Mid", "Zebra"],
        "every distinct name once, alphabetically"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn distinct_event_types_returns_empty_on_an_empty_table() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let types = store
        .distinct_event_types()
        .await
        .expect("distinct_event_types");
    assert!(types.is_empty(), "no events means no types");

    teardown_test_db(&db).await;
}

async fn insert_thread_event_at_seq(
    pool: &PgPool,
    id: Uuid,
    created: DateTime<Utc>,
    thread_id: Uuid,
    sequence: i64,
) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, created, thread_id, sequence) \
         VALUES ($1, 'TextStreamed', $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(json!({ "summary": "fixture" }))
    .bind(created)
    .bind(thread_id)
    .bind(sequence)
    .execute(pool)
    .await
    .expect("insert thread event at seq");
}

#[tokio::test]
async fn get_thread_events_page_skips_the_auxiliary_tail_in_a_generic_plan() {
    let (pool, db) = setup_test_db().await;
    let thread = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, thread_id, event_type, created, payload)
         SELECT gen_random_uuid(), $1,
                CASE WHEN n <= 150 THEN 'TextStreamed'
                     WHEN n % 10 = 0 THEN 'ModelCallFailed'
                     ELSE 'ContextCaptured' END,
                now() + n * interval '1 second',
                jsonb_build_object('purpose', 'cache_keep_alive', 'summary', n)
         FROM generate_series(1, 12000) n",
    )
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events (id, thread_id, event_type, payload)
         SELECT gen_random_uuid(), t.id, 'TextStreamed', '{}'::jsonb
         FROM (SELECT gen_random_uuid() AS id FROM generate_series(1, 1000)) t
         CROSS JOIN generate_series(1, 10)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE events").execute(&pool).await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(&format!(
        "PREPARE drawable_page(uuid, timestamptz, bigint, bigint) AS {}",
        thread_events_page_sql(),
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    let plan = sqlx::query_scalar::<_, String>(&format!(
        "EXPLAIN (ANALYZE, BUFFERS) EXECUTE drawable_page('{thread}', NULL, NULL, 31)",
    ))
    .fetch_all(&mut *tx)
    .await
    .unwrap()
    .join("\n");
    sqlx::query("DEALLOCATE drawable_page")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    teardown_test_db(&db).await;

    assert!(
        plan.contains("$2 IS NULL"),
        "expected a generic plan:\n{plan}"
    );
    assert!(
        plan.contains("idx_events_thread_drawable_created_seq"),
        "the actual page query must use the drawable index:\n{plan}"
    );
    assert!(
        !plan.contains("Rows Removed by Filter"),
        "the first page must not scan any discarded tail rows:\n{plan}"
    );
}

#[tokio::test]
async fn get_thread_events_page_returns_the_newest_rows_oldest_first() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..10i64 {
        insert_thread_event_at_seq(
            &pool,
            Uuid::new_v4(),
            base + chrono::Duration::seconds(i),
            thread,
            1000 + i,
        )
        .await;
    }

    let page = store
        .get_thread_events_page(thread, None, 4)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![1006, 1007, 1008, 1009], "newest four, ascending");
    assert!(page.has_more, "six older events remain");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_serves_a_short_thread_whole() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..3i64 {
        insert_thread_event_at_seq(
            &pool,
            Uuid::new_v4(),
            base + chrono::Duration::seconds(i),
            thread,
            1000 + i,
        )
        .await;
    }

    let page = store
        .get_thread_events_page(thread, None, 50)
        .await
        .expect("page");
    assert_eq!(page.events.len(), 3, "the whole thread fits");
    assert!(!page.has_more, "nothing older to fetch");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_walks_backwards_without_overlap_or_gap() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..10i64 {
        insert_thread_event_at_seq(
            &pool,
            Uuid::new_v4(),
            base + chrono::Duration::seconds(i),
            thread,
            1000 + i,
        )
        .await;
    }

    let mut seen: Vec<i64> = Vec::new();
    let mut cursor: Option<(DateTime<Utc>, i64)> = None;
    loop {
        let page = store
            .get_thread_events_page(thread, cursor, 3)
            .await
            .expect("page");
        let first = page.events.first().expect("a non-empty page");
        cursor = Some((first.created, first.sequence));
        let mut seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
        seqs.append(&mut seen);
        seen = seqs;
        if !page.has_more {
            break;
        }
    }

    let expected: Vec<i64> = (1000..1010).collect();
    assert_eq!(seen, expected, "every event once, in order");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_is_correct_when_sequence_runs_against_the_clock() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..6i64 {
        insert_thread_event_at_seq(
            &pool,
            Uuid::new_v4(),
            base + chrono::Duration::seconds(i),
            thread,
            2000 - i,
        )
        .await;
    }

    let page = store
        .get_thread_events_page(thread, None, 2)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![1996, 1995], "the two newest BY CLOCK");

    let first = page.events.first().unwrap();
    let older = store
        .get_thread_events_page(thread, Some((first.created, first.sequence)), 2)
        .await
        .expect("older page");
    let older_seqs: Vec<i64> = older.events.iter().map(|e| e.sequence).collect();
    assert_eq!(older_seqs, vec![1998, 1997], "the next two back, no gap");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_is_scoped_to_its_thread() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..4i64 {
        insert_thread_event_at_seq(&pool, Uuid::new_v4(), base, mine, 1000 + i).await;
        insert_thread_event_at_seq(&pool, Uuid::new_v4(), base, theirs, 2000 + i).await;
    }

    let page = store
        .get_thread_events_page(mine, None, 10)
        .await
        .expect("page");
    assert_eq!(page.events.len(), 4, "only this thread's events");
    assert!(
        page.events.iter().all(|e| e.sequence < 2000),
        "no rows from the sibling thread"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_reports_the_threads_true_max_sequence() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for i in 0..6i64 {
        insert_thread_event_at_seq(
            &pool,
            Uuid::new_v4(),
            base + chrono::Duration::seconds(i),
            thread,
            2000 - i,
        )
        .await;
    }

    let page = store
        .get_thread_events_page(thread, None, 2)
        .await
        .expect("page");
    let in_page = page.events.iter().map(|e| e.sequence).max().unwrap();
    assert_eq!(in_page, 1996, "the page's own highest");
    assert_eq!(
        page.max_sequence,
        Some(2000),
        "the thread's highest, which the page does not hold"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_reports_no_max_sequence_for_an_empty_thread() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());

    let page = store
        .get_thread_events_page(Uuid::new_v4(), None, 10)
        .await
        .expect("page");
    assert!(page.events.is_empty());
    assert_eq!(page.max_sequence, None);

    teardown_test_db(&db).await;
}

async fn insert_typed_thread_event(
    pool: &PgPool,
    thread_id: Uuid,
    seq: i64,
    event_type: &str,
    payload: serde_json::Value,
) {
    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, created, thread_id, sequence) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(event_type)
    .bind(payload)
    .bind(base + chrono::Duration::seconds(seq))
    .bind(thread_id)
    .bind(seq)
    .execute(pool)
    .await
    .expect("insert typed thread event");
}

async fn insert_message(pool: &PgPool, thread_id: Uuid, seq: i64) {
    let payload = json!({ "text": "hello", "channel": "chat" });
    insert_typed_thread_event(pool, thread_id, seq, "MessageReceived", payload).await;
}

async fn insert_capture(
    pool: &PgPool,
    thread_id: Uuid,
    seq: i64,
    purpose: crate::engine::thread_events::ContextPurpose,
) {
    let event =
        crate::engine::thread_events::aux_capture::auxiliary_capture(purpose, "m", 1, None, false);
    let payload = serde_json::to_value(&event).expect("serialize capture");
    insert_typed_thread_event(pool, thread_id, seq, "ContextCaptured", payload).await;
}

async fn insert_turn_capture(pool: &PgPool, thread_id: Uuid, seq: i64) {
    insert_capture(
        pool,
        thread_id,
        seq,
        crate::engine::thread_events::ContextPurpose::Turn,
    )
    .await;
}

async fn insert_auxiliary_capture(pool: &PgPool, thread_id: Uuid, seq: i64) {
    insert_capture(
        pool,
        thread_id,
        seq,
        crate::engine::thread_events::ContextPurpose::Title,
    )
    .await;
}

#[tokio::test]
async fn get_thread_events_page_skips_auxiliary_captures_and_keeps_turn_captures() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    insert_message(&pool, thread, 1).await;
    insert_turn_capture(&pool, thread, 2).await;
    insert_auxiliary_capture(&pool, thread, 3).await;
    insert_message(&pool, thread, 4).await;
    insert_auxiliary_capture(&pool, thread, 5).await;
    insert_auxiliary_capture(&pool, thread, 6).await;

    let page = store
        .get_thread_events_page(thread, None, 2)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![2, 4], "the newest two drawable rows");
    assert!(page.has_more, "the message at 1 remains");
    assert_eq!(
        page.max_sequence,
        Some(6),
        "the watermark counts the auxiliary captures the page skips"
    );

    let older = store
        .get_thread_events_page(thread, Some((page.events[0].created, 2)), 2)
        .await
        .expect("older page");
    let older_seqs: Vec<i64> = older.events.iter().map(|e| e.sequence).collect();
    assert_eq!(older_seqs, vec![1]);
    assert!(!older.has_more);

    let unpaged = store
        .get_thread_events_by_seq(thread, None)
        .await
        .expect("unpaged read");
    assert_eq!(unpaged.len(), 6, "the unpaged read stays complete");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_classifies_every_purpose_like_the_transcript() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    insert_turn_capture(&pool, thread, 1).await;
    let explicit_turn = json!({ "producer": "main_llm", "purpose": "turn" });
    insert_typed_thread_event(&pool, thread, 2, "ContextCaptured", explicit_turn).await;
    let auxiliary = crate::engine::thread_events::ALL_PURPOSES
        .iter()
        .filter(|p| !p.is_turn());
    for (i, purpose) in auxiliary.enumerate() {
        insert_capture(&pool, thread, 10 + i as i64, *purpose).await;
    }

    let page = store
        .get_thread_events_page(thread, None, 100)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![1, 2], "only the two turn captures are drawable");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_has_no_more_when_only_auxiliary_captures_remain() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    insert_auxiliary_capture(&pool, thread, 1).await;
    insert_auxiliary_capture(&pool, thread, 2).await;
    insert_message(&pool, thread, 3).await;
    insert_message(&pool, thread, 4).await;

    let page = store
        .get_thread_events_page(thread, None, 2)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![3, 4]);
    assert!(!page.has_more, "only auxiliary captures lie behind");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_skips_failed_model_calls() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    insert_message(&pool, thread, 1).await;
    insert_message(&pool, thread, 2).await;
    let failure = json!({ "model": "m", "failure": "other", "purpose": "summary_compaction" });
    for seq in 3..=5 {
        insert_typed_thread_event(&pool, thread, seq, "ModelCallFailed", failure.clone()).await;
    }

    let page = store
        .get_thread_events_page(thread, None, 1)
        .await
        .expect("page");
    let seqs: Vec<i64> = page.events.iter().map(|e| e.sequence).collect();
    assert_eq!(seqs, vec![2], "the newest drawable row, not a failure");
    assert!(page.has_more, "the message at 1 remains");
    assert_eq!(page.max_sequence, Some(5));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_reports_max_sequence_when_no_rows_are_drawable() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();

    for seq in 1..=3 {
        insert_auxiliary_capture(&pool, thread, seq).await;
    }

    let page = store
        .get_thread_events_page(thread, None, 10)
        .await
        .expect("page");
    assert!(page.events.is_empty());
    assert!(!page.has_more);
    assert_eq!(page.max_sequence, Some(3));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn get_thread_events_page_reports_the_latest_coding_agent_started_behind_the_page() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let thread = Uuid::new_v4();
    let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();

    let insert = |seq: i64, event_type: &'static str, payload: serde_json::Value| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO events (id, event_type, payload, created, thread_id, sequence) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(Uuid::new_v4())
            .bind(event_type)
            .bind(payload)
            .bind(base + chrono::Duration::seconds(seq))
            .bind(thread)
            .bind(seq)
            .execute(&pool)
            .await
            .expect("insert event");
        }
    };

    insert(
        1,
        "SessionStarted",
        json!({ "coding_agent": "claude-code" }),
    )
    .await;
    insert(2, "MessageReceived", json!({ "text": "one" })).await;
    insert(3, "SessionStarted", json!({ "coding_agent": "pi" })).await;
    insert(4, "MessageReceived", json!({ "text": "two" })).await;
    insert(5, "SessionStarted", json!({ "coding_agent": "codex" })).await;
    insert(6, "MessageReceived", json!({ "text": "three" })).await;

    let newest = store
        .get_thread_events_page(thread, None, 3)
        .await
        .expect("newest page");
    assert!(newest.has_more);
    assert_eq!(newest.events[0].sequence, 4);
    assert_eq!(newest.prior_coding_agent.as_deref(), Some("pi"));

    let floor = (newest.events[0].created, newest.events[0].sequence);
    let middle = store
        .get_thread_events_page(thread, Some(floor), 2)
        .await
        .expect("middle page");
    assert!(middle.has_more);
    assert_eq!(middle.events[0].sequence, 2);
    assert_eq!(middle.prior_coding_agent.as_deref(), Some("claude-code"));

    let floor = (middle.events[0].created, middle.events[0].sequence);
    let oldest = store
        .get_thread_events_page(thread, Some(floor), 2)
        .await
        .expect("oldest page");
    assert!(!oldest.has_more);
    assert_eq!(oldest.prior_coding_agent, None);

    let legacy_thread = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, created, thread_id, sequence) \
         VALUES ($1, 'SessionStarted', $2, $3, $4, 1)",
    )
    .bind(Uuid::new_v4())
    .bind(json!({ "session_id": "" }))
    .bind(base)
    .bind(legacy_thread)
    .execute(&pool)
    .await
    .expect("insert legacy SessionStarted");
    insert_thread_event_at_seq(
        &pool,
        Uuid::new_v4(),
        base + chrono::Duration::seconds(1),
        legacy_thread,
        2,
    )
    .await;

    let legacy_page = store
        .get_thread_events_page(legacy_thread, None, 1)
        .await
        .expect("legacy page");
    assert!(legacy_page.has_more);
    assert_eq!(
        legacy_page.prior_coding_agent.as_deref(),
        Some("claude-code")
    );

    teardown_test_db(&db).await;
}

async fn a_thread_with_side_questions(pool: &PgPool) -> (Uuid, Uuid) {
    let thread_id = Uuid::new_v4();
    let ts = Utc.timestamp_opt(1_700_000_900, 0).unwrap();
    insert_thread_event(pool, Uuid::new_v4(), "MessageReceived", ts, thread_id).await;
    let side_row = Uuid::new_v4();
    for (i, &name) in ThreadEvent::SIDE_QUESTION_EVENT_TYPES.iter().enumerate() {
        let id = if i == 0 { side_row } else { Uuid::new_v4() };
        insert_thread_event(pool, id, name, ts, thread_id).await;
    }
    (thread_id, side_row)
}

#[tokio::test]
async fn query_events_never_returns_a_side_question_in_any_mode() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let (thread_id, side_row) = a_thread_with_side_questions(&pool).await;

    let everything = store
        .query_events(EventQueryFilters::default(), 50)
        .await
        .unwrap();
    assert_eq!(
        everything
            .iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        vec!["MessageReceived"]
    );
    let by_thread = store
        .query_events(
            EventQueryFilters {
                thread_id: Some(thread_id),
                ..Default::default()
            },
            50,
        )
        .await
        .unwrap();
    assert_eq!(by_thread.len(), 1);
    for &name in ThreadEvent::SIDE_QUESTION_EVENT_TYPES {
        let by_type = store
            .query_events(
                EventQueryFilters {
                    event_type: Some(name),
                    ..Default::default()
                },
                50,
            )
            .await
            .unwrap();
        assert!(by_type.is_empty(), "{name} came back by type");
    }
    let by_id = store
        .query_events(
            EventQueryFilters {
                event_id: Some(side_row),
                ..Default::default()
            },
            50,
        )
        .await
        .unwrap();
    assert!(by_id.is_empty(), "a side question came back by id");
    let paged = match store
        .query_events_paged(EventQueryFilters::default(), 50)
        .await
        .unwrap()
    {
        QueryEventsResult::Events(e) => e,
        QueryEventsResult::CursorNotFound => panic!("no cursor was passed"),
    };
    assert_eq!(paged.len(), 1);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn counts_and_distinct_types_never_include_a_side_question() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    a_thread_with_side_questions(&pool).await;

    assert_eq!(
        store.count_events(None, None, None, None).await.unwrap().0,
        1
    );
    for &name in ThreadEvent::SIDE_QUESTION_EVENT_TYPES {
        assert_eq!(
            store
                .count_events(Some(name), None, None, None)
                .await
                .unwrap(),
            (0, 0),
            "{name} was counted"
        );
    }
    let by_type = store.count_events_by_type(None, None, None).await.unwrap();
    assert_eq!(
        by_type
            .iter()
            .map(|(t, _, _)| t.as_str())
            .collect::<Vec<_>>(),
        vec!["MessageReceived"]
    );
    assert_eq!(
        store.distinct_event_types().await.unwrap(),
        vec!["MessageReceived"]
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_recent_thread_window_skips_side_questions() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let (thread_id, _) = a_thread_with_side_questions(&pool).await;

    let window = store.get_recent_thread_events(thread_id, 1).await.unwrap();
    assert_eq!(
        window
            .iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        vec!["MessageReceived"]
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn events_of_types_chronological_returns_only_the_named_types() {
    let (pool, db_name) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let wanted_a = Uuid::new_v4();
    let wanted_b = Uuid::new_v4();
    insert_event(
        &pool,
        wanted_b,
        "ResponseGenerated",
        t0 + chrono::Duration::seconds(2),
    )
    .await;
    insert_event(
        &pool,
        Uuid::new_v4(),
        "TextStreamed",
        t0 + chrono::Duration::seconds(1),
    )
    .await;
    insert_event(&pool, wanted_a, "MessageReceived", t0).await;

    let rows = store
        .events_of_types_chronological(&["MessageReceived", "ResponseGenerated"])
        .await
        .unwrap();
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![wanted_a, wanted_b]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn get_conversation_events_until_reads_one_thread_and_artifact_writes() {
    let (pool, db_name) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
    let early = Uuid::new_v4();
    let artifact = Uuid::new_v4();
    insert_thread_event(&pool, early, "MessageReceived", t0, mine).await;
    insert_thread_event(&pool, Uuid::new_v4(), "MessageReceived", t0, other).await;
    insert_event(
        &pool,
        artifact,
        "ArtifactUpdated",
        t0 + chrono::Duration::seconds(1),
    )
    .await;
    let late = t0 + chrono::Duration::seconds(5);
    insert_thread_event(&pool, Uuid::new_v4(), "MessageReceived", late, mine).await;

    let rows = store
        .get_conversation_events_until(Some(mine), t0 + chrono::Duration::seconds(2))
        .await
        .unwrap();
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![early, artifact]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn masking_writes_advance_event_history_generation() {
    let (pool, db_name) = setup_test_db().await;
    let mut before = EventHistoryStamp::read(&pool).await.unwrap().generation;
    for (sql, advances) in [
        (
            "INSERT INTO credentials (service_name, auth_type, auth_value) \
             VALUES ('generation-test', 'bearer', 'lsec1:initial')",
            true,
        ),
        ("UPDATE credentials SET auth_value = 'lsec1:changed' WHERE service_name = 'generation-test'", true),
        ("DELETE FROM credentials WHERE service_name = 'generation-test'", true),
        ("INSERT INTO environment_variables (name, value) VALUES ('GENERATION_TEST', 'initial')", true),
        ("UPDATE environment_variables SET value = 'changed' WHERE name = 'GENERATION_TEST'", true),
        ("DELETE FROM environment_variables WHERE name = 'GENERATION_TEST'", true),
        ("INSERT INTO events (id, event_type, payload) VALUES (gen_random_uuid(), 'GenerationTest', '{}')", false),
        ("UPDATE events SET payload = '{\"edited\": true}' WHERE event_type = 'GenerationTest'", true),
        ("DELETE FROM events WHERE event_type = 'GenerationTest'", true),
        (
            "INSERT INTO oauth_accounts (provider, access_token, scopes) \
             VALUES ('generation-test', 'lsec1:initial', 'test')",
            true,
        ),
        ("DELETE FROM oauth_accounts WHERE provider = 'generation-test'", true),
        ("TRUNCATE oauth_accounts CASCADE", true),
        (
            "INSERT INTO oauth_accounts (provider, access_token, scopes) \
             VALUES ('generation-test', 'lsec1:initial', 'test')",
            true,
        ),
        ("UPDATE oauth_accounts SET access_token = 'lsec1:rotated' WHERE provider = 'generation-test'", false),
    ] {
        let result = sqlx::query(sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
        if !sql.starts_with("TRUNCATE") {
            assert_eq!(result.rows_affected(), 1, "{sql}");
        }
        let after = EventHistoryStamp::read(&pool).await.unwrap().generation;
        assert_eq!(after, before + i64::from(advances), "{sql}");
        before = after;
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn sequence_pages_follow_sequence_and_detect_deleted_prefix() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let late = Utc::now();
    let early = late - chrono::Duration::seconds(1);
    insert_event(&pool, ids[0], "A", late).await;
    insert_event(&pool, ids[1], "B", early).await;
    insert_event(&pool, ids[2], "A", early).await;
    let seq = store
        .get_event_by_id(ids[1])
        .await
        .unwrap()
        .unwrap()
        .sequence
        .unwrap();
    let filters = || EventQueryFilters {
        event_types: Some(&["A", "B"]),
        ..Default::default()
    };
    let first = store.sequence_page(filters(), 0, seq, 1).await.unwrap();
    assert_eq!(first.events[0].id, ids[0]);
    let second = store
        .sequence_page(filters(), first.events[0].sequence.unwrap(), seq, 2)
        .await
        .unwrap();
    assert_eq!(
        second.events.iter().map(|row| row.id).collect::<Vec<_>>(),
        [ids[1]]
    );
    assert_eq!(second.stamp, first.stamp);

    sqlx::query("DELETE FROM events WHERE id = $1")
        .bind(ids[0])
        .execute(&pool)
        .await
        .unwrap();
    assert_ne!(EventHistoryStamp::read(&pool).await.unwrap(), first.stamp);
    assert!(store.get_event_by_id(ids[1]).await.unwrap().is_some());
    teardown_test_db(&db).await;
}
