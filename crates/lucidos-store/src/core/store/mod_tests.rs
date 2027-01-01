use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};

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
