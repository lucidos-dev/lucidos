use super::*;
use crate::core::store::EventHistoryStamp;
use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};
use crate::engine::projection_checkpoint::Operation;

#[derive(Deserialize)]
pub(super) struct CheckpointRequest {
    operation: Operation,
    stamp: EventHistoryStamp,
    text: String,
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/events/projection-checkpoint", post(transform))
}

async fn transform(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CheckpointRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, &'static str)> {
    let SubprocessOrigin::Subprocess {
        emitting_trigger_id: Some(trigger),
        ..
    } = subprocess_origin(&headers)
    else {
        return Err((StatusCode::FORBIDDEN, "A local trigger origin is required"));
    };
    let unavailable = |_| (StatusCode::SERVICE_UNAVAILABLE, "Event history unavailable");
    let stale = (StatusCode::CONFLICT, "Checkpoint is no longer valid");
    let stamp = EventHistoryStamp::read(&state.pool)
        .await
        .map_err(unavailable)?;
    if stamp != request.stamp {
        return Err(stale);
    }
    let text = state
        .engine
        .projection_checkpoints
        .transform(stamp.clone(), &trigger, request.operation, &request.text)
        .ok_or(stale)?;
    if EventHistoryStamp::read(&state.pool)
        .await
        .map_err(unavailable)?
        != stamp
    {
        return Err(stale);
    }
    Ok(Json(serde_json::json!({ "text": text })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
    };

    #[tokio::test]
    async fn checkpoint_requires_its_trigger_and_current_history() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let state = crate::test_support::test_state(engine, workspace.path().to_path_buf()).await;
        let stamp = EventHistoryStamp::read(&pool).await.unwrap();
        init_agent_origin_secret("projection-test-origin".to_owned());
        let headers = |trigger| {
            let mut headers = HeaderMap::new();
            let token = mint_agent_origin_token(None, 0, Some(trigger)).unwrap();
            headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
            headers
        };
        let request = |headers, operation, text: String| {
            transform(
                State(state.clone()),
                headers,
                Json(CheckpointRequest {
                    operation,
                    stamp: stamp.clone(),
                    text,
                }),
            )
        };

        let cleartext = "projection test fixture";
        assert_eq!(
            request(HeaderMap::new(), Operation::Seal, cleartext.to_owned())
                .await
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN,
        );
        let Json(sealed) = request(
            headers("example-trigger"),
            Operation::Seal,
            cleartext.to_owned(),
        )
        .await
        .unwrap();
        let sealed = sealed["text"].as_str().unwrap();
        assert_eq!(
            request(
                headers("example-trigger"),
                Operation::Open,
                sealed.to_owned()
            )
            .await
            .unwrap()
            .0["text"],
            cleartext,
        );
        assert_eq!(
            request(
                headers("another-trigger"),
                Operation::Open,
                sealed.to_owned()
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT,
        );

        sqlx::query("DELETE FROM events WHERE event_type = 'ProjectionTestEvent'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            request(
                headers("example-trigger"),
                Operation::Open,
                sealed.to_owned()
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT,
        );
        drop(state);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }
}
