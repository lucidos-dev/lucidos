mod common;

mod migration_tests {
    use crate::common::{setup_test_db, teardown_test_db};
    use serde_json::{json, Value};
    use sqlx::PgPool;
    use uuid::Uuid;

    #[tokio::test]
    async fn catalog_probe_reports_migrated_columns() {
        std::env::var("TEST_DATABASE_URL").expect("run the catalog probe through test-engine.sh");
        let (pool, db_name) = setup_test_db().await;
        let columns = sqlx::query_as::<_, (String, String, String)>(
            "SELECT c.relname::text, a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod)
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE current_database()::text = $1 AND n.nspname = 'public'
               AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY c.relname, a.attnum",
        )
        .bind(&db_name)
        .fetch_all(&pool)
        .await;
        pool.close().await;
        teardown_test_db(&db_name).await;

        let columns = columns.expect("read the migrated fixture catalog");
        assert!(
            columns.iter().any(|(table, column, ty)| {
                table == "events" && column == "event_type" && ty == "text"
            }),
            "expected the migrated fixture to contain public.events.event_type (text)"
        );
        for (table, column, ty) in columns {
            lucidos_store::log_legacy!(@CatalogProbe, "public.{table}.{column}: {ty}");
        }
    }

    const FIX_INVOCATION_SQL: &str =
        include_str!("../migrations/20260420195145_fix_trigger_invocation_event_only_backfill.sql");

    const RENAME_TRIGGER_RUN_TEXT_TO_INTENT_SQL: &str =
        include_str!("../migrations/20260429213500_rename_trigger_run_text_to_intent.sql");

    const MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL: &str =
        include_str!("../migrations/20260516195912_migrate_trigger_on_to_subscription_list.sql");

    const BAD_MIGRATION_INSTALLED_ON: &str =
        "(SELECT installed_on FROM _sqlx_migrations WHERE version = 20260420164143)";

    #[derive(Clone, Copy)]
    enum StartedShape {
        Modern,
        Legacy,
    }

    async fn insert_trigger_config(
        pool: &PgPool,
        event_type: &str,
        trigger_id: &str,
        name: &str,
        on_event: Option<&str>,
        schedule: &[&str],
        created_offset_secs: i64,
    ) {
        let payload = json!({
            "trigger_id": trigger_id,
            "name": name,
            "on": on_event,
            "schedule": schedule,
        });
        sqlx::query(&format!(
            "INSERT INTO events (id, event_type, payload, created)
         VALUES ($1, $2, $3, {BAD_MIGRATION_INSTALLED_ON} - make_interval(secs => $4))"
        ))
        .bind(Uuid::new_v4())
        .bind(event_type)
        .bind(payload)
        .bind(created_offset_secs as f64)
        .execute(pool)
        .await
        .expect("insert trigger config");
    }

    enum CreatedAt {
        BeforeBadMigration { offset_secs: i64 },
        AfterBadMigration,
    }

    async fn insert_trigger_started(
        pool: &PgPool,
        shape: StartedShape,
        trigger_id_or_hash: &str,
        name: &str,
        invocation: Value,
        when: CreatedAt,
    ) -> Uuid {
        let event_id = Uuid::new_v4();
        let (id_field, name_field) = match shape {
            StartedShape::Modern => ("trigger_id", "trigger_name"),
            StartedShape::Legacy => ("task_id", "task_name"),
        };
        let payload = json!({
            id_field: trigger_id_or_hash,
            name_field: name,
            "invocation": invocation,
        });
        let created_sql = match when {
            CreatedAt::BeforeBadMigration { offset_secs } => {
                format!("{BAD_MIGRATION_INSTALLED_ON} - make_interval(secs => {offset_secs})")
            }
            CreatedAt::AfterBadMigration => {
                format!("{BAD_MIGRATION_INSTALLED_ON} + INTERVAL '1 second'")
            }
        };
        sqlx::query(&format!(
            "INSERT INTO events (id, event_type, payload, created)
         VALUES ($1, 'TriggerStarted', $2, {created_sql})"
        ))
        .bind(event_id)
        .bind(payload)
        .execute(pool)
        .await
        .expect("insert trigger started");
        event_id
    }

    async fn invocation_of(pool: &PgPool, event_id: Uuid) -> Value {
        sqlx::query_scalar::<_, Value>("SELECT payload->'invocation' FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read invocation")
    }

    #[tokio::test]
    async fn fix_invocation_promotes_event_only_legacy_runs_to_event_kind() {
        let (pool, db_name) = setup_test_db().await;

        let event_only = "11111111-1111-1111-1111-111111111111";
        let schedule_only = "22222222-2222-2222-2222-222222222222";
        let hybrid = "33333333-3333-3333-3333-333333333333";

        insert_trigger_config(
            &pool,
            "TriggerCreated",
            event_only,
            "E2E Tests on Project Hardened",
            Some("ProjectHardened"),
            &[],
            7200,
        )
        .await;
        insert_trigger_config(
            &pool,
            "TriggerCreated",
            schedule_only,
            "Midnight Compile & Test Fix",
            None,
            &["0 0 0 * * *"],
            7200,
        )
        .await;
        insert_trigger_config(
            &pool,
            "TriggerCreated",
            hybrid,
            "Hybrid Trigger",
            Some("SomethingHappened"),
            &["0 0 9 * * *"],
            7200,
        )
        .await;

        let legacy_event_only = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            event_only,
            "E2E Tests on Project Hardened",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;
        let legacy_schedule_only = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            schedule_only,
            "Midnight Compile & Test Fix",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;
        let legacy_hybrid = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            hybrid,
            "Hybrid Trigger",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;
        let legacy_event_only_taskid = insert_trigger_started(
            &pool,
            StartedShape::Legacy,
            event_only,
            "E2E Tests on Project Hardened",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;

        let new_event_only = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            event_only,
            "E2E Tests on Project Hardened",
            json!({"kind": "Schedule"}),
            CreatedAt::AfterBadMigration,
        )
        .await;

        sqlx::raw_sql(FIX_INVOCATION_SQL)
            .execute(&pool)
            .await
            .expect("run corrective migration");

        assert_eq!(
            invocation_of(&pool, legacy_event_only).await,
            json!({"kind": "Event", "event_type": "ProjectHardened"}),
            "event-only legacy run must be promoted to Event invocation",
        );
        assert_eq!(
            invocation_of(&pool, legacy_event_only_taskid).await,
            json!({"kind": "Event", "event_type": "ProjectHardened"}),
            "event-only legacy run with task_id field must also be promoted",
        );
        assert_eq!(
            invocation_of(&pool, legacy_schedule_only).await,
            json!({"kind": "Schedule"}),
            "schedule-only legacy run must stay as Schedule",
        );
        assert_eq!(
            invocation_of(&pool, legacy_hybrid).await,
            json!({"kind": "Schedule"}),
            "hybrid run is ambiguous — leave the bad-migration default in place",
        );
        assert_eq!(
            invocation_of(&pool, new_event_only).await,
            json!({"kind": "Schedule"}),
            "events created after the bad migration ran must not be touched",
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn fix_invocation_falls_back_to_name_when_legacy_task_id_does_not_match() {
        let (pool, db_name) = setup_test_db().await;

        let real_trigger_id = "55555555-5555-5555-5555-555555555555";
        let unrelated_task_hash = "99999999-9999-9999-9999-999999999999";

        insert_trigger_config(
            &pool,
            "TriggerCreated",
            real_trigger_id,
            "E2E Tests on Project Hardened",
            Some("ProjectHardened"),
            &[],
            7200,
        )
        .await;

        let legacy_started_by_name = insert_trigger_started(
            &pool,
            StartedShape::Legacy,
            unrelated_task_hash,
            "E2E Tests on Project Hardened",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;

        sqlx::raw_sql(FIX_INVOCATION_SQL)
            .execute(&pool)
            .await
            .expect("run corrective migration");

        assert_eq!(
            invocation_of(&pool, legacy_started_by_name).await,
            json!({"kind": "Event", "event_type": "ProjectHardened"}),
            "name-based fallback must promote legacy run whose task_id was a derived hash",
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn fix_invocation_uses_latest_trigger_config_at_time_of_run() {
        let (pool, db_name) = setup_test_db().await;

        let trigger_id = "44444444-4444-4444-4444-444444444444";

        insert_trigger_config(
            &pool,
            "TriggerCreated",
            trigger_id,
            "Was Schedule, Now Event",
            None,
            &["0 0 8 * * *"],
            10_800,
        )
        .await;

        let started_under_schedule = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            trigger_id,
            "Was Schedule, Now Event",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 9000 },
        )
        .await;

        insert_trigger_config(
            &pool,
            "TriggerUpdated",
            trigger_id,
            "Was Schedule, Now Event",
            Some("UserSignedUp"),
            &[],
            7200,
        )
        .await;

        let started_under_event = insert_trigger_started(
            &pool,
            StartedShape::Modern,
            trigger_id,
            "Was Schedule, Now Event",
            json!({"kind": "Schedule"}),
            CreatedAt::BeforeBadMigration { offset_secs: 3600 },
        )
        .await;

        sqlx::raw_sql(FIX_INVOCATION_SQL)
            .execute(&pool)
            .await
            .expect("run corrective migration");

        assert_eq!(
            invocation_of(&pool, started_under_schedule).await,
            json!({"kind": "Schedule"}),
            "run that happened while trigger was schedule-only must stay Schedule",
        );
        assert_eq!(
            invocation_of(&pool, started_under_event).await,
            json!({"kind": "Event", "event_type": "UserSignedUp"}),
            "run that happened after trigger became event-only must be Event",
        );

        teardown_test_db(&db_name).await;
    }

    async fn insert_event_with_payload(pool: &PgPool, event_type: &str, payload: Value) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO events (id, event_type, payload) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(event_type)
            .bind(payload)
            .execute(pool)
            .await
            .expect("insert event");
        id
    }

    async fn insert_event_with_created_offset(
        pool: &PgPool,
        event_type: &str,
        payload: Value,
        created_offset_secs: i64,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            r#"INSERT INTO events (id, event_type, payload, created)
           VALUES ($1, $2, $3, NOW() - make_interval(secs => $4))"#,
        )
        .bind(id)
        .bind(event_type)
        .bind(payload)
        .bind(created_offset_secs as f64)
        .execute(pool)
        .await
        .expect("insert event");
        id
    }

    async fn run_payload_of(pool: &PgPool, event_id: Uuid) -> Value {
        sqlx::query_scalar::<_, Value>("SELECT payload->'run' FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read run payload")
    }

    #[tokio::test]
    async fn rename_trigger_run_text_to_intent_rewrites_intent_variant() {
        let (pool, db_name) = setup_test_db().await;

        let created_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "11111111-1111-1111-1111-111111111111",
                "name": "Old-shape Created",
                "schedule": ["0 0 8 * * *"],
                "timezone": "Europe/Oslo",
                "run": { "type": "intent", "text": "Notify me about X", "knowhow": ["domain"] },
            }),
        )
        .await;
        let updated_id = insert_event_with_payload(
            &pool,
            "TriggerUpdated",
            json!({
                "trigger_id": "11111111-1111-1111-1111-111111111111",
                "run": { "type": "intent", "text": "Updated intent", "knowhow": [] },
            }),
        )
        .await;

        sqlx::raw_sql(RENAME_TRIGGER_RUN_TEXT_TO_INTENT_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            run_payload_of(&pool, created_id).await,
            json!({ "type": "intent", "intent": "Notify me about X", "knowhow": ["domain"] }),
            "TriggerCreated.run.text must move to run.intent",
        );
        assert_eq!(
            run_payload_of(&pool, updated_id).await,
            json!({ "type": "intent", "intent": "Updated intent", "knowhow": [] }),
            "TriggerUpdated.run.text must move to run.intent",
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rename_trigger_run_text_to_intent_leaves_other_shapes_alone() {
        let (pool, db_name) = setup_test_db().await;

        let script_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "22222222-2222-2222-2222-222222222222",
                "name": "Script trigger",
                "run": { "type": "script", "path": "oura/run.py" },
            }),
        )
        .await;
        let already_new_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "33333333-3333-3333-3333-333333333333",
                "name": "Already migrated",
                "run": { "type": "intent", "intent": "Already canonical", "knowhow": [] },
            }),
        )
        .await;
        let unrelated_id = insert_event_with_payload(
            &pool,
            "MessageReceived",
            json!({ "text": "this is the chat text field, not a trigger run" }),
        )
        .await;

        sqlx::raw_sql(RENAME_TRIGGER_RUN_TEXT_TO_INTENT_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            run_payload_of(&pool, script_id).await,
            json!({ "type": "script", "path": "oura/run.py" }),
            "script-variant runs must be untouched",
        );
        assert_eq!(
            run_payload_of(&pool, already_new_id).await,
            json!({ "type": "intent", "intent": "Already canonical", "knowhow": [] }),
            "already-canonical runs must be untouched",
        );
        let chat_text: String =
            sqlx::query_scalar("SELECT payload->>'text' FROM events WHERE id = $1")
                .bind(unrelated_id)
                .fetch_one(&pool)
                .await
                .expect("read chat text");
        assert_eq!(
            chat_text, "this is the chat text field, not a trigger run",
            "non-trigger event types' top-level `text` must be untouched",
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rename_trigger_run_text_to_intent_strips_stale_text_when_both_keys_present() {
        let (pool, db_name) = setup_test_db().await;

        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "55555555-5555-5555-5555-555555555555",
                "name": "Both keys",
                "run": {
                    "type": "intent",
                    "text": "STALE — must be stripped",
                    "intent": "Canonical — must be preserved",
                    "knowhow": [],
                },
            }),
        )
        .await;

        sqlx::raw_sql(RENAME_TRIGGER_RUN_TEXT_TO_INTENT_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            run_payload_of(&pool, event_id).await,
            json!({ "type": "intent", "intent": "Canonical — must be preserved", "knowhow": [] }),
            "stale `text` must be stripped without clobbering existing `intent`",
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rename_trigger_run_text_to_intent_is_idempotent() {
        let (pool, db_name) = setup_test_db().await;

        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "44444444-4444-4444-4444-444444444444",
                "name": "Old shape",
                "run": { "type": "intent", "text": "Original", "knowhow": [] },
            }),
        )
        .await;

        for _ in 0..3 {
            sqlx::raw_sql(RENAME_TRIGGER_RUN_TEXT_TO_INTENT_SQL)
                .execute(&pool)
                .await
                .expect("run migration");
        }

        assert_eq!(
            run_payload_of(&pool, event_id).await,
            json!({ "type": "intent", "intent": "Original", "knowhow": [] }),
            "running the migration multiple times must converge to the same result",
        );

        teardown_test_db(&db_name).await;
    }

    async fn on_payload_of(pool: &PgPool, event_id: Uuid) -> Value {
        sqlx::query_scalar::<_, Value>(
            "SELECT COALESCE(payload->'on', 'null'::jsonb) FROM events WHERE id = $1",
        )
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("read on payload")
    }

    async fn has_top_level_condition(pool: &PgPool, event_id: Uuid) -> bool {
        sqlx::query_scalar::<_, bool>("SELECT payload ? 'condition' FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read condition presence")
    }

    #[tokio::test]
    async fn migrate_on_string_with_sibling_condition_becomes_one_entry_array() {
        let (pool, db_name) = setup_test_db().await;

        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "11111111-1111-1111-1111-111111111111",
                "name": "Sleep nudge",
                "on": "OuraSleepImported",
                "condition": { "sleep_score": { "$lt": 70 } },
            }),
        )
        .await;

        sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            on_payload_of(&pool, event_id).await,
            json!([{
                "event_type": "OuraSleepImported",
                "condition": { "sleep_score": { "$lt": 70 } }
            }]),
        );
        assert!(
            !has_top_level_condition(&pool, event_id).await,
            "top-level condition key must be removed after migration"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn migrate_on_string_without_condition_becomes_one_entry_array_no_condition() {
        let (pool, db_name) = setup_test_db().await;

        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "22222222-2222-2222-2222-222222222222",
                "name": "Simple event trigger",
                "on": "EmailReceived",
            }),
        )
        .await;

        sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            on_payload_of(&pool, event_id).await,
            json!([{ "event_type": "EmailReceived" }]),
            "no sibling condition → entry omits condition (skip_serializing_if = Option::is_none)"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn migrate_already_array_shape_untouched() {
        let (pool, db_name) = setup_test_db().await;

        let canonical = json!([
            { "event_type": "A", "condition": { "x": 1 } },
            { "event_type": "B" }
        ]);
        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "33333333-3333-3333-3333-333333333333",
                "name": "Already migrated",
                "on": canonical.clone(),
            }),
        )
        .await;

        sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(on_payload_of(&pool, event_id).await, canonical);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn migrate_orphan_condition_update_folds_into_prior_single_subscription() {
        let (pool, db_name) = setup_test_db().await;

        let trigger_id = "44444444-4444-4444-4444-444444444444";

        let created_id = insert_event_with_created_offset(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": trigger_id,
                "name": "Sleep nudge",
                "on": "OuraSleepImported",
            }),
            60,
        )
        .await;

        let orphan_update_id = insert_event_with_created_offset(
            &pool,
            "TriggerUpdated",
            json!({
                "trigger_id": trigger_id,
                "condition": { "sleep_score": { "$lt": 70 } },
            }),
            30,
        )
        .await;

        sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            on_payload_of(&pool, created_id).await,
            json!([{ "event_type": "OuraSleepImported" }]),
            "TriggerCreated with bare `on` string becomes a one-entry array",
        );
        assert_eq!(
            on_payload_of(&pool, orphan_update_id).await,
            json!([{
                "event_type": "OuraSleepImported",
                "condition": { "sleep_score": { "$lt": 70 } }
            }]),
            "Orphan condition-only update folds into the prior subscription's entry",
        );
        assert!(
            !has_top_level_condition(&pool, orphan_update_id).await,
            "orphan condition key must be gone after migration"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn migrate_orphan_condition_update_dropped_when_no_single_prior() {
        let (pool, db_name) = setup_test_db().await;

        let trigger_id = "55555555-5555-5555-5555-555555555555";

        insert_event_with_created_offset(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": trigger_id,
                "name": "Multi-sub",
                "on": [
                    { "event_type": "A", "condition": { "a": 1 } },
                    { "event_type": "B", "condition": { "b": 2 } }
                ],
            }),
            60,
        )
        .await;

        let orphan_update_id = insert_event_with_created_offset(
            &pool,
            "TriggerUpdated",
            json!({
                "trigger_id": trigger_id,
                "condition": { "stale": true },
            }),
            30,
        )
        .await;

        sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
            .execute(&pool)
            .await
            .expect("run migration");

        assert_eq!(
            on_payload_of(&pool, orphan_update_id).await,
            json!(null),
            "orphan update without a foldable prior keeps its absent `on`",
        );
        assert!(
            !has_top_level_condition(&pool, orphan_update_id).await,
            "orphan condition key must be dropped even when not folded"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn migrate_on_to_subscription_list_is_idempotent() {
        let (pool, db_name) = setup_test_db().await;

        let event_id = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": "66666666-6666-6666-6666-666666666666",
                "name": "Sleep nudge",
                "on": "OuraSleepImported",
                "condition": { "sleep_score": { "$lt": 70 } },
            }),
        )
        .await;

        for _ in 0..3 {
            sqlx::raw_sql(MIGRATE_TRIGGER_ON_TO_SUBSCRIPTION_LIST_SQL)
                .execute(&pool)
                .await
                .expect("run migration");
        }

        assert_eq!(
            on_payload_of(&pool, event_id).await,
            json!([{
                "event_type": "OuraSleepImported",
                "condition": { "sleep_score": { "$lt": 70 } }
            }]),
            "running the migration multiple times must converge to the same result",
        );

        teardown_test_db(&db_name).await;
    }

    const RENAME_USER_PROMPT_INJECTED_SQL: &str = include_str!(
        "../migrations/20261008112539_rename_user_prompt_injected_to_prompt_injected.sql"
    );

    async fn event_row(pool: &PgPool, event_id: Uuid) -> (String, Value) {
        sqlx::query_as::<_, (String, Value)>("SELECT event_type, payload FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read event")
    }

    fn subscriptions_naming(name: &str) -> Value {
        json!([
            { "event_type": "ChangeApplied" },
            { "event_type": name, "condition": { "mode": "human" } },
            { "event_type": "ToolCalled", "condition": { "name": "Bash" } },
        ])
    }

    #[tokio::test]
    async fn rename_user_prompt_injected_reaches_rows_and_every_subscription() {
        let (pool, db_name) = setup_test_db().await;
        let old = "UserPromptInjected";

        let injected = insert_event_with_payload(
            &pool,
            old,
            json!({ "type": old, "text": "carry on", "mode": "engine" }),
        )
        .await;
        let untagged =
            insert_event_with_payload(&pool, old, json!({ "text": "carry on", "mode": "agent" }))
                .await;
        let trigger_id = "55555555-5555-5555-5555-555555555555";
        let created = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({
                "trigger_id": trigger_id,
                "name": "Watch interjections",
                "run": { "type": "intent", "intent": "Tell me", "knowhow": [] },
                "on": subscriptions_naming(old),
            }),
        )
        .await;
        let updated = insert_event_with_payload(
            &pool,
            "TriggerUpdated",
            json!({ "trigger_id": trigger_id, "on": subscriptions_naming(old) }),
        )
        .await;
        let wait_started = insert_event_with_payload(
            &pool,
            "EventWaitStarted",
            json!({ "type": "EventWaitStarted", "on": subscriptions_naming(old), "reason": "r" }),
        )
        .await;
        let wait_canceled = insert_event_with_payload(
            &pool,
            "EventWaitCanceled",
            json!({ "type": "EventWaitCanceled", "on": subscriptions_naming(old), "reason": "r" }),
        )
        .await;
        let delivered = insert_event_with_payload(
            &pool,
            "EventWaitDelivered",
            json!({ "type": "EventWaitDelivered", "event_type": old, "payload": {} }),
        )
        .await;

        let other_row = insert_event_with_payload(
            &pool,
            "MessageReceived",
            json!({ "type": "MessageReceived", "text": "UserPromptInjected" }),
        )
        .await;
        let other_trigger_payload = json!({
            "trigger_id": "66666666-6666-6666-6666-666666666666",
            "name": "Unrelated",
            "run": { "type": "intent", "intent": "x", "knowhow": [] },
            "on": [{ "event_type": "ChangeApplied" }],
        });
        let other_trigger =
            insert_event_with_payload(&pool, "TriggerCreated", other_trigger_payload.clone()).await;

        let watching = Uuid::new_v4();
        let unrelated = Uuid::new_v4();
        let untouched_waits =
            json!([{ "wait_id": "b", "on": [{ "event_type": "ChangeApplied" }] }]);
        sqlx::query(
        "INSERT INTO thread_summaries (thread_id, title, source, message_count, last_activity, live_event_waits) \
         VALUES ($1, 't', 'chat', 1, NOW(), $2), ($3, 'u', 'chat', 1, NOW(), $4)",
    )
    .bind(watching)
    .bind(json!([
        { "wait_id": "a", "on": subscriptions_naming(old), "reason": "r" },
        { "wait_id": "c", "on": [], "reason": "empty" },
    ]))
    .bind(unrelated)
    .bind(&untouched_waits)
    .execute(&pool)
    .await
    .expect("insert thread_summaries");

        for _ in 0..2 {
            sqlx::raw_sql(RENAME_USER_PROMPT_INJECTED_SQL)
                .execute(&pool)
                .await
                .expect("run migration");
        }

        let (event_type, payload) = event_row(&pool, injected).await;
        assert_eq!(event_type, "PromptInjected");
        assert_eq!(payload["type"], "PromptInjected");
        let event: lucidos_store::engine::thread_events::ThreadEvent =
            serde_json::from_value(payload).expect("the rewritten row deserializes");
        assert_eq!(event.event_type(), "PromptInjected");

        let (event_type, payload) = event_row(&pool, untagged).await;
        assert_eq!(event_type, "PromptInjected");
        assert_eq!(
            payload,
            json!({ "text": "carry on", "mode": "agent" }),
            "an untagged payload gains no tag",
        );
        let event =
            lucidos_store::engine::thread_events::ThreadEvent::from_stored(&event_type, payload)
                .expect("the untagged row reads back");
        assert_eq!(event.event_type(), "PromptInjected");

        let renamed = subscriptions_naming("PromptInjected");
        for id in [created, updated, wait_started, wait_canceled] {
            assert_eq!(
                event_row(&pool, id).await.1["on"],
                renamed,
                "order and conditions kept"
            );
        }
        assert_eq!(
            event_row(&pool, delivered).await.1["event_type"],
            "PromptInjected"
        );

        let (_, created_payload) = event_row(&pool, created).await;
        let on: Vec<lucidos_store::core::event_subscription::EventSubscription> =
            serde_json::from_value(created_payload["on"].clone())
                .expect("the rewritten trigger subscriptions deserialize");
        assert!(
            lucidos_store::core::event_subscription::EventSubscription::any_matches(
                &on,
                "PromptInjected",
                &json!({ "mode": "human" }),
            )
        );

        let waits: Value = sqlx::query_scalar(
            "SELECT live_event_waits FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(watching)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            waits,
            json!([
                { "wait_id": "a", "on": renamed, "reason": "r" },
                { "wait_id": "c", "on": [], "reason": "empty" },
            ])
        );

        assert_eq!(
            event_row(&pool, other_row).await,
            (
                "MessageReceived".to_string(),
                json!({ "type": "MessageReceived", "text": "UserPromptInjected" })
            ),
            "prose naming the old event stays as written",
        );
        assert_eq!(
            event_row(&pool, other_trigger).await.1,
            other_trigger_payload
        );
        let other_waits: Value = sqlx::query_scalar(
            "SELECT live_event_waits FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(unrelated)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(other_waits, untouched_waits);

        teardown_test_db(&db_name).await;
    }

    const RENAME_COMMAND_GUARD_CODING_AGENTS_SQL: &str = include_str!(
    "../migrations/20261110090530_rename_command_guard_coding_agents_to_coding_agent_auto_answer.sql"
);

    #[tokio::test]
    async fn coding_agent_auto_answer_keeps_what_each_workspace_ran() {
        let (pool, db_name) = setup_test_db().await;
        use lucidos_store::core::prefs::{CODING_AGENT_AUTO_ANSWER, COMMAND_GUARD};
        let old = "command_guard_coding_agents";
        let (new, guard) = (CODING_AGENT_AUTO_ANSWER.key(), COMMAND_GUARD.key());
        let cases = [
            (Some("true"), Some("true"), Some("true")),
            (Some("true"), Some("false"), Some("false")),
            (Some("true"), None, Some("true")),
            (Some("false"), Some("true"), Some("false")),
            (Some("false"), Some("false"), Some("false")),
            (Some("false"), None, None),
            (None, Some("true"), Some("false")),
            (None, Some("false"), Some("false")),
            (None, None, None),
        ];
        for (guard_row, old_row, expected) in cases {
            sqlx::query("DELETE FROM preferences WHERE key = ANY($1)")
                .bind(vec![old, new, guard])
                .execute(&pool)
                .await
                .unwrap();
            for (key, value) in [(guard, guard_row), (old, old_row)] {
                if let Some(value) = value {
                    sqlx::query("INSERT INTO preferences (key, value) VALUES ($1, $2)")
                        .bind(key)
                        .bind(value)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
            }

            sqlx::raw_sql(RENAME_COMMAND_GUARD_CODING_AGENTS_SQL)
                .execute(&pool)
                .await
                .expect("the migration runs");

            let stored: Option<String> =
                sqlx::query_scalar("SELECT value FROM preferences WHERE key = $1")
                    .bind(new)
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
            let case = format!("guard {guard_row:?}, old row {old_row:?}");
            assert_eq!(stored.as_deref(), expected, "{case}");
            let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM preferences WHERE key = $1")
                .bind(old)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(left, 0, "{case}: no old row survives");
        }

        teardown_test_db(&db_name).await;
    }

    const RENAME_AGENT_BRAND_COLOURS_SQL: &str = include_str!(
        "../migrations/20261125103854_rename_agent_brand_colours_to_agent_icon_colors.sql"
    );

    #[tokio::test]
    async fn agent_icon_colors_keep_each_devices_choice() {
        let (pool, db_name) = setup_test_db().await;
        let old = "agent-brand-colours"; // INVARIANT: Legacy key kept for migration coverage.
        let new = lucidos_store::core::prefs::AGENT_ICON_COLORS.key();
        let rows: [(&str, Option<&str>, &str); 5] = [
            (old, Some("dev-on"), "true"),
            (old, Some("dev-off"), "false"),
            (old, None, "false"),
            (old, Some("dev-both"), "false"),
            (new, Some("dev-both"), "theme"),
        ];
        for (key, device, value) in rows {
            sqlx::query("INSERT INTO preferences (key, device_id, value) VALUES ($1, $2, $3)")
                .bind(key)
                .bind(device)
                .bind(value)
                .execute(&pool)
                .await
                .unwrap();
        }

        sqlx::raw_sql(RENAME_AGENT_BRAND_COLOURS_SQL)
            .execute(&pool)
            .await
            .expect("the migration runs");

        let stored: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT device_id, value FROM preferences WHERE key = $1 ORDER BY device_id NULLS FIRST",
    )
    .bind(new)
    .fetch_all(&pool)
    .await
    .unwrap();
        let expected = [
            (None, "muted"),
            (Some("dev-both"), "theme"),
            (Some("dev-off"), "muted"),
            (Some("dev-on"), "brand"),
        ]
        .map(|(device, value)| (device.map(str::to_string), value.to_string()));
        assert_eq!(stored, expected);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM preferences WHERE key = $1")
            .bind(old)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "no old row survives");

        teardown_test_db(&db_name).await;
    }

    const RENAME_OPERATOR_AND_PEOPLE_TO_USER_SQL: &str =
        include_str!("../migrations/20261111091917_rename_operator_and_people_to_user.sql");

    #[tokio::test]
    async fn rename_operator_and_people_to_user_rewrites_names_only() {
        let (pool, db_name) = setup_test_db().await;
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let posted = insert_event_with_payload(
            &pool,
            "PeopleMessagePosted",
            json!({ "text": "Kim, look?", "mentioned_operator_ids": ["op-2"] }),
        )
        .await;
        let plain =
            insert_event_with_payload(&pool, "PeopleMessagePosted", json!({ "text": "hi" })).await;
        let watched =
            insert_event_with_payload(&pool, "WorkItemWatched", json!({ "operator_id": "op-2" }))
                .await;
        let own_watch = insert_event_with_payload(&pool, "WorkItemWatched", json!({})).await;
        let trigger = insert_event_with_payload(
            &pool,
            "TriggerCreated",
            json!({ "trigger_id": "t", "on": subscriptions_naming("PeopleMessagePosted") }),
        )
        .await;
        let grouped = insert_event_with_payload(
        &pool,
        "NotificationCreated",
        json!({ "title": "Kim", "push_group": { "kind": "people_messages", "thread_id": "t" } }),
    )
    .await;
        let before = count().await;

        for _ in 0..2 {
            sqlx::raw_sql(RENAME_OPERATOR_AND_PEOPLE_TO_USER_SQL)
                .execute(&pool)
                .await
                .expect("the migration runs");
        }

        assert_eq!(count().await, before, "no event row is lost");
        assert_eq!(
            event_row(&pool, posted).await,
            (
                "UserOnlyMessagePosted".to_string(),
                json!({ "text": "Kim, look?", "mentioned_user_ids": ["op-2"] })
            )
        );
        assert_eq!(
            event_row(&pool, plain).await,
            ("UserOnlyMessagePosted".to_string(), json!({ "text": "hi" }))
        );
        assert_eq!(
            event_row(&pool, watched).await.1,
            json!({ "user_id": "op-2" })
        );
        assert_eq!(event_row(&pool, own_watch).await.1, json!({}));
        assert_eq!(
            event_row(&pool, trigger).await.1["on"],
            subscriptions_naming("UserOnlyMessagePosted")
        );
        assert_eq!(
            event_row(&pool, grouped).await.1,
            json!({ "title": "Kim", "push_group": { "kind": "user_only_messages", "thread_id": "t" } })
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rename_operator_and_people_to_user_renames_the_delivery_tables() {
        let (pool, db_name) = setup_test_db().await;
        sqlx::raw_sql(
            "ALTER TABLE user_only_message_notices RENAME TO people_message_notices;
         ALTER INDEX user_only_message_notices_pkey RENAME TO people_message_notices_pkey;
         ALTER INDEX user_only_message_notices_pending RENAME TO people_message_notices_pending;
         ALTER TABLE user_only_message_dispatches RENAME TO people_message_dispatches;
         ALTER INDEX user_only_message_dispatches_pkey RENAME TO people_message_dispatches_pkey;
         ALTER TABLE people_message_dispatches RENAME CONSTRAINT
             user_only_message_dispatches_notification_id_fkey
             TO people_message_dispatches_notification_id_fkey;
         ALTER TABLE user_only_message_push_receipts RENAME TO people_message_push_receipts;",
        )
        .execute(&pool)
        .await
        .expect("the old names are restored");
        let event_id = Uuid::new_v4();
        sqlx::query("INSERT INTO people_message_notices (event_id, notice) VALUES ($1, $2)")
            .bind(event_id)
            .bind(json!({ "text": "Kim, look?", "people_only": true }))
            .execute(&pool)
            .await
            .unwrap();

        for _ in 0..2 {
            sqlx::raw_sql(RENAME_OPERATOR_AND_PEOPLE_TO_USER_SQL)
                .execute(&pool)
                .await
                .expect("the migration runs");
        }

        let notice: Value =
            sqlx::query_scalar("SELECT notice FROM user_only_message_notices WHERE event_id = $1")
                .bind(event_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(notice, json!({ "text": "Kim, look?", "user_only": true }));
        let old_names: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM pg_class WHERE relname LIKE 'people\\_message\\_%') \
              + (SELECT COUNT(*) FROM pg_constraint WHERE conname LIKE 'people\\_message\\_%')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(old_names, 0, "no table, index or key keeps the old name");

        teardown_test_db(&db_name).await;
    }

    const REMOVE_DELETE_LEFTOVERS_SQL: &str =
        include_str!("../migrations/20261227144625_remove_what_earlier_thread_deletes_left.sql");

    async fn insert_system_event(
        pool: &PgPool,
        (event_type, aggregate, aggregate_id): (&str, &str, &str),
        data: Value,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO events (id, event_type, aggregate, aggregate_id, payload)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(event_type)
        .bind(aggregate)
        .bind(aggregate_id)
        .bind(json!({ "type": event_type, "data": data }))
        .execute(pool)
        .await
        .expect("insert system event");
        id
    }

    async fn insert_trigger_copy(
        pool: &PgPool,
        origin: Option<Uuid>,
        source: Option<Uuid>,
        copied: Value,
    ) -> Uuid {
        let entry = Uuid::new_v4();
        let request = json!({
            "type": "event-trigger", "trigger_id": "t", "event_type": "X", "depth": 1,
            "event_payload": copied, "origin_thread_id": origin, "source_event_id": source,
        });
        sqlx::query(
            "INSERT INTO thread_queue (id, kind, request) VALUES ($1, 'event-trigger', $2)",
        )
        .bind(entry)
        .bind(&request)
        .execute(pool)
        .await
        .expect("insert queue entry");
        insert_system_event(
            pool,
            ("ThreadQueued", "thread_queue", &entry.to_string()),
            json!({ "entry_id": entry, "kind": "event-trigger", "request": request }),
        )
        .await
    }

    async fn insert_notification(pool: &PgPool, thread: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO notifications (id, title, message, thread_id) VALUES ($1, 'a', 'b', $2)",
        )
        .bind(id)
        .bind(thread)
        .execute(pool)
        .await
        .expect("insert notification");
        id
    }

    async fn sorted_ids(pool: &PgPool, sql: &str) -> Vec<Uuid> {
        sqlx::query_scalar(sql).fetch_all(pool).await.unwrap()
    }

    async fn history_generation(pool: &PgPool) -> i64 {
        sqlx::query_scalar("SELECT generation FROM event_history_generation")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
        ids.sort();
        ids
    }

    const EVENT_IDS: &str = "SELECT id FROM events ORDER BY id";

    #[tokio::test]
    async fn clean_up_removes_only_what_recorded_deletes_left() {
        let (pool, db_name) = setup_test_db().await;
        let [deleted, reused, live, unrecorded] = [(); 4].map(|()| Uuid::new_v4());
        let gone = || Some(Uuid::new_v4());
        let ops = ("ThreadsDeleted", "ops", "global");
        let note = ("NotificationCreated", "notification", "n");

        let mut kept = vec![
            insert_system_event(&pool, ops, json!({ "thread_ids": [deleted, reused] })).await,
            insert_system_event(&pool, ops, json!({ "thread_ids": ["not-an-id", 7] })).await,
            insert_system_event(&pool, ops, json!({ "thread_ids": "not-a-list" })).await,
            insert_system_event(&pool, ops, json!({})).await,
            insert_system_event(
                &pool,
                ("ThreadsDeleted", "domain", "d"),
                json!({ "thread_ids": [live] }),
            )
            .await,
        ];
        for thread in [reused, live] {
            sqlx::query("INSERT INTO thread_summaries (thread_id) VALUES ($1)")
                .bind(thread)
                .execute(&pool)
                .await
                .expect("insert summary");
        }

        let owned = insert_system_event(&pool, note, json!({ "thread_id": deleted })).await;
        let mut removed = vec![owned];
        let id_text = deleted.to_string();
        for (event, data) in [
            (
                ("ThreadQueueAdmitted", "thread_queue", "e"),
                json!({ "thread_id": deleted }),
            ),
            (
                ("ReviewVerdictRecorded", "review", &*id_text),
                json!({ "text": "x" }),
            ),
            (
                ("SubThreadCardOpened", "sub_thread_card", "c"),
                json!({ "child_thread_id": deleted }),
            ),
            (
                ("SubThreadCardOpened", "sub_thread_card", "c"),
                json!({ "source_thread_id": deleted }),
            ),
            (note, json!({ "event_id": owned })),
        ] {
            removed.push(insert_system_event(&pool, event, data).await);
        }
        let by_origin =
            insert_trigger_copy(&pool, Some(deleted), gone(), json!({ "text": "x" })).await;
        let nested =
            insert_trigger_copy(&pool, None, Some(by_origin), json!({ "text": "x" })).await;
        removed.extend([
            by_origin,
            nested,
            insert_trigger_copy(&pool, None, Some(nested), json!({ "text": "x" })).await,
            insert_trigger_copy(&pool, Some(deleted), None, json!({ "text": "x" })).await,
            insert_trigger_copy(&pool, None, gone(), json!({ "thread_id": deleted })).await,
            insert_trigger_copy(
                &pool,
                None,
                gone(),
                json!({ "steps": [{ "receipt": { "parent_thread_id": deleted } }] }),
            )
            .await,
            insert_trigger_copy(&pool, None, Some(owned), json!({ "text": "x" })).await,
        ]);

        let domain = insert_system_event(
            &pool,
            ("DataImported", "domain", "d"),
            json!({ "thread_id": deleted }),
        )
        .await;
        let mention = json!({ "writer_thread_id": deleted });
        kept.extend([
            domain,
            insert_system_event(&pool, ("ArtifactUpdated", "artifact", "a"), mention).await,
            insert_trigger_copy(
                &pool,
                Some(deleted),
                Some(domain),
                json!({ "thread_id": deleted }),
            )
            .await,
            insert_trigger_copy(&pool, None, gone(), json!({ "note": deleted })).await,
            insert_trigger_copy(&pool, None, gone(), json!({ "thread_ids": [deleted] })).await,
        ]);
        for thread in [reused, live, unrecorded] {
            kept.push(insert_system_event(&pool, note, json!({ "thread_id": thread })).await);
            kept.push(
                insert_trigger_copy(&pool, Some(thread), gone(), json!({ "thread_id": thread }))
                    .await,
            );
        }
        insert_notification(&pool, deleted).await;
        let kept_notifications = vec![
            insert_notification(&pool, reused).await,
            insert_notification(&pool, live).await,
        ];

        let mut all = kept.clone();
        all.extend(&removed);
        assert_eq!(sorted_ids(&pool, EVENT_IDS).await, sorted(all));

        let mut generations = Vec::new();
        for _ in 0..2 {
            sqlx::raw_sql(REMOVE_DELETE_LEFTOVERS_SQL)
                .execute(&pool)
                .await
                .expect("the migration runs");
            generations.push(history_generation(&pool).await);
        }

        assert_eq!(sorted_ids(&pool, EVENT_IDS).await, sorted(kept));
        assert_eq!(
            sorted_ids(&pool, "SELECT id FROM thread_queue ORDER BY id").await,
            sorted_ids(
                &pool,
                "SELECT aggregate_id::uuid FROM events WHERE event_type = 'ThreadQueued' ORDER BY 1",
            )
            .await,
            "a queue entry goes with its record, and only then"
        );
        assert_eq!(
            sorted_ids(&pool, "SELECT id FROM notifications ORDER BY id").await,
            sorted(kept_notifications)
        );
        assert_eq!(
            generations[0], generations[1],
            "a second run removes nothing"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn clean_up_leaves_a_workspace_without_deletes_untouched() {
        let (pool, db_name) = setup_test_db().await;
        insert_trigger_copy(
            &pool,
            Some(Uuid::new_v4()),
            Some(Uuid::new_v4()),
            json!({ "thread_id": Uuid::new_v4() }),
        )
        .await;
        let events = sorted_ids(&pool, EVENT_IDS).await;
        let generation = history_generation(&pool).await;

        sqlx::raw_sql(REMOVE_DELETE_LEFTOVERS_SQL)
            .execute(&pool)
            .await
            .expect("the migration runs");

        assert_eq!(sorted_ids(&pool, EVENT_IDS).await, events);
        assert_eq!(history_generation(&pool).await, generation);

        teardown_test_db(&db_name).await;
    }
}
