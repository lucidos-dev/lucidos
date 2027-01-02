use super::super::error::ApiError;
use super::super::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{routing::get, Json, Router};
use serde::Deserialize;
use sqlx::Connection as _;

const MAX_ROWS: usize = 1000;

fn statement_timeout() -> String {
    let timeout = lucidos_gateway_stamp::workspace_operation::OWNING_AGENT_SQL_TIMEOUT;
    format!("SET LOCAL statement_timeout = '{}ms'", timeout.as_millis())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Statement {
    sql: String,
}

/// INVARIANT: Only the receive-act router merges this, so no other caller
/// reaches it. Each handler still refuses a request outside an act.
pub(super) fn router() -> Router<AppState> {
    Router::new().route("/owning-agent/sql", get(query).post(exec))
}

fn owning_agent() -> Result<crate::engine::thread_events::MessageOrigin, ApiError> {
    super::owning_agent().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "Only an owning agent's act runs SQL here.",
        )
    })
}

/// This workspace's agent role URL, never the engine's own.
fn agent_url() -> Result<String, ApiError> {
    crate::core::lucidos_database_url_env()
        .map(|(_, url)| url)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "This workspace has no agent database role yet.",
            )
        })
}

async fn connect(url: &str) -> Result<sqlx::PgConnection, ApiError> {
    sqlx::PgConnection::connect(url).await.map_err(|e| {
        crate::log_legacy!("[OwningAgent] Could not connect as the agent role: {e}");
        ApiError::internal("Could not connect to this workspace's database.")
    })
}

fn refused(error: sqlx::Error) -> ApiError {
    match error.as_database_error() {
        Some(db) => ApiError::bad_request(format!("The statement failed: {}", db.message())),
        None => ApiError::internal(format!("The statement did not run: {error}")),
    }
}

fn statement(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

async fn begin<'c>(
    connection: &'c mut sqlx::PgConnection,
    mode: &str,
) -> Result<sqlx::Transaction<'c, sqlx::Postgres>, ApiError> {
    let mut tx = connection.begin().await.map_err(refused)?;
    for setting in [mode, &statement_timeout()] {
        sqlx::query(setting)
            .execute(&mut *tx)
            .await
            .map_err(refused)?;
    }
    Ok(tx)
}

async fn query(Query(request): Query<Statement>) -> Result<Json<serde_json::Value>, ApiError> {
    owning_agent()?;
    Ok(Json(run_query(&agent_url()?, &request.sql).await?))
}

/// Run one statement read-only and return at most `MAX_ROWS` rows as JSON.
async fn run_query(url: &str, sql: &str) -> Result<serde_json::Value, ApiError> {
    let mut connection = connect(url).await?;
    let mut tx = begin(&mut connection, "SET TRANSACTION READ ONLY").await?;
    let wrapped = format!(
        "SELECT coalesce(json_agg(r), '[]'::json) FROM \
         (SELECT * FROM ({}\n) q LIMIT {}) r",
        statement(sql),
        MAX_ROWS + 1
    );
    let rows: serde_json::Value = sqlx::query_scalar(&wrapped)
        .fetch_one(&mut *tx)
        .await
        .map_err(refused)?;
    tx.rollback().await.map_err(refused)?;
    let serde_json::Value::Array(mut rows) = rows else {
        return Err(ApiError::internal("The query returned no row list."));
    };
    let truncated = rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    Ok(serde_json::json!({ "rows": rows, "truncated": truncated }))
}

async fn exec(
    State(state): State<AppState>,
    Json(request): Json<Statement>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::engine::event_bus::{BusEvent, SystemEvent};
    use sha2::{Digest as _, Sha256};
    let actor = owning_agent()?;
    let url = agent_url()?;
    // INVARIANT: A commit always records its event. The task outlives a
    // dropped request, so a hop timeout cannot cut between the two.
    let recorded = tokio::spawn(async move {
        let rows_affected = run_exec(&url, &request.sql).await?;
        state
            .engine
            .event_bus
            .emit(BusEvent::System(SystemEvent::OwningAgentSqlExecuted {
                statement_digest: format!("{:x}", Sha256::digest(request.sql.as_bytes())),
                rows_affected,
                actor,
            }))
            .await
            .map_err(|e| {
                crate::log_legacy!("[OwningAgent] Could not record a committed statement: {e}");
                ApiError::internal("The statement committed, but Lucidos could not record it.")
            })?;
        Ok::<_, ApiError>(rows_affected)
    });
    let rows_affected = recorded
        .await
        .map_err(|e| ApiError::internal(format!("The statement's outcome is unknown: {e}")))??;
    Ok(Json(serde_json::json!({ "rows_affected": rows_affected })))
}

/// Run one statement in a read-write transaction and commit it.
async fn run_exec(url: &str, sql: &str) -> Result<u64, ApiError> {
    let mut connection = connect(url).await?;
    let mut tx = begin(&mut connection, "SET TRANSACTION READ WRITE").await?;
    let rows_affected = sqlx::query(statement(sql))
        .execute(&mut *tx)
        .await
        .map_err(refused)?
        .rows_affected();
    tx.commit().await.map_err(refused)?;
    Ok(rows_affected)
}

#[cfg(test)]
#[path = "workspace_operations_sql_tests.rs"]
mod tests;
