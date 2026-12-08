use super::*;
use crate::test_support::{setup_test_db, teardown_test_db, test_db_url};

struct MachineMade {
    pool: sqlx::PgPool,
    db_name: String,
    url: String,
    role: String,
}

async fn machine_made() -> MachineMade {
    let (pool, db_name) = setup_test_db().await;
    let url = crate::core::agent_role::provision(&pool, &test_db_url(&db_name), Some("agent"))
        .await
        .unwrap();
    let mut connection = connect(&url).await.unwrap();
    let role = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
    MachineMade {
        pool,
        db_name,
        url,
        role,
    }
}

impl MachineMade {
    async fn drop(self) {
        self.pool.close().await;
        teardown_test_db(&self.db_name).await;
        let admin = sqlx::PgPool::connect(&test_db_url("postgres"))
            .await
            .unwrap();
        sqlx::query(&format!("DROP ROLE IF EXISTS \"{}\"", self.role))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
    }

    async fn probes(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM preferences WHERE key = 'probe'")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn denied(result: Result<impl std::fmt::Debug, ApiError>) -> bool {
    match result {
        Err(error) => {
            error.status == StatusCode::BAD_REQUEST && error.message.contains("permission denied")
        }
        Ok(_) => false,
    }
}

#[tokio::test]
async fn a_query_returns_rows_as_json_and_caps_them() {
    let ws = machine_made().await;
    let reply = run_query(&ws.url, "SELECT g AS n FROM generate_series(1, 3) g;")
        .await
        .unwrap();
    assert_eq!(
        reply,
        serde_json::json!({"rows":[{"n":1},{"n":2},{"n":3}], "truncated": false})
    );
    let capped = run_query(&ws.url, "SELECT g FROM generate_series(1, 1500) g -- tail")
        .await
        .unwrap();
    assert_eq!(capped["rows"].as_array().unwrap().len(), MAX_ROWS);
    assert_eq!(capped["truncated"], true);
    ws.drop().await;
}

#[tokio::test]
async fn a_query_never_writes() {
    let ws = machine_made().await;
    for sql in [
        "WITH d AS (INSERT INTO preferences (key, value) VALUES ('probe', '1') RETURNING 1) \
         SELECT * FROM d",
        "SELECT 1) q; INSERT INTO preferences (key, value) VALUES ('probe', '1'); SELECT (1",
    ] {
        assert!(run_query(&ws.url, sql).await.is_err(), "{sql}");
    }
    assert_eq!(ws.probes().await, 0);
    ws.drop().await;
}

#[tokio::test]
async fn exec_holds_exactly_the_machine_made_agent_role() {
    let ws = machine_made().await;
    assert_eq!(
        run_exec(
            &ws.url,
            "INSERT INTO preferences (key, value) VALUES ('probe', '1')"
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(ws.probes().await, 1);
    assert_eq!(
        run_exec(&ws.url, "UPDATE events SET created = created WHERE false")
            .await
            .unwrap(),
        0,
        "a machine-made agent role writes events (ADR 0686)"
    );
    assert!(denied(
        run_exec(&ws.url, "DELETE FROM _sqlx_migrations").await
    ));
    assert!(denied(
        run_exec(&ws.url, "UPDATE credentials SET auth_value = 'x'").await
    ));
    assert!(denied(
        run_query(&ws.url, "SELECT auth_value FROM credentials").await
    ));
    let two = "INSERT INTO preferences (key, value) VALUES ('probe', '2'); \
               INSERT INTO preferences (key, value) VALUES ('probe', '3')";
    assert!(run_exec(&ws.url, two).await.is_err(), "one statement only");
    assert_eq!(ws.probes().await, 1);
    ws.drop().await;
}

#[tokio::test]
async fn sql_runs_only_inside_an_owning_agent_act() {
    let refused = query(Query(Statement {
        sql: "SELECT 1".into(),
    }))
    .await
    .unwrap_err();
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
}
