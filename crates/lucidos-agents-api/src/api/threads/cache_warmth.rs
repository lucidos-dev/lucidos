use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::AppState;
use crate::engine::cache_ttl::{CacheLifetime, CacheTtl};
use crate::engine::switch_estimate::{cache_remaining_and_ttl, CacheRemaining};
use crate::engine::thread_events::{
    CacheKeepAliveNotKeptReason, CacheKeepAliveStatus, CodingAgent,
};

#[derive(Debug, Serialize)]
pub(in crate::api) struct CacheWarmth {
    warmth: Warmth,
    remaining_secs: Option<i64>,
    keep_alive: Option<CacheKeepAliveResponse>,
    ttl: Option<WarmthTtl>,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::api) struct CacheWarmthQuery {
    #[serde(default)]
    generic_keep_alive_reason: bool,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum CacheKeepAliveResponse {
    Current(CacheKeepAliveStatus),
    Legacy(LegacyKeepAliveStatus),
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum LegacyKeepAliveStatus {
    NotKept { reason: LegacyUnsupportedAgent },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum LegacyUnsupportedAgent {
    Codex,
    Pi,
}

impl CacheKeepAliveResponse {
    fn for_request(
        status: CacheKeepAliveStatus,
        query: &CacheWarmthQuery,
        coding_agent: Option<&str>,
    ) -> Self {
        if !query.generic_keep_alive_reason
            && matches!(
                status,
                CacheKeepAliveStatus::NotKept {
                    reason: CacheKeepAliveNotKeptReason::UnsupportedAgent,
                    ..
                }
            )
        {
            let reason = match coding_agent.and_then(CodingAgent::parse) {
                Some(CodingAgent::Codex) => LegacyUnsupportedAgent::Codex,
                Some(CodingAgent::Pi) => LegacyUnsupportedAgent::Pi,
                _ => return Self::Current(status),
            };
            return Self::Legacy(LegacyKeepAliveStatus::NotKept { reason });
        }
        Self::Current(status)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct WarmthTtl {
    lifetime: CacheLifetime,
    evidence: TtlEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum TtlEvidence {
    Reported,
    Requested,
}

impl WarmthTtl {
    fn of(ttl: CacheTtl) -> Option<Self> {
        let (lifetime, evidence) = match ttl {
            CacheTtl::Reported(lifetime) => (lifetime, TtlEvidence::Reported),
            CacheTtl::Requested(lifetime) => (lifetime, TtlEvidence::Requested),
            CacheTtl::Unknown => return None,
        };
        Some(Self { lifetime, evidence })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Warmth {
    Warm,
    Cold,
    Unknown,
}

pub(in crate::api) async fn get_cache_warmth(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    Query(query): Query<CacheWarmthQuery>,
) -> Result<Json<CacheWarmth>, ApiError> {
    let thread_id = Uuid::parse_str(&thread_id)
        .map_err(|e| ApiError::bad_request(format!("Invalid thread id: {e}")))?;
    let coding_agent: Option<String> =
        sqlx::query_scalar("SELECT coding_agent FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(ApiError::db)?
            .ok_or_else(|| ApiError::not_found(format!("Thread {thread_id} does not exist")))?;
    let (remaining, ttl) = cache_remaining_and_ttl(&state.pool, thread_id)
        .await
        .map_err(ApiError::db)?;
    let (warmth, remaining_secs, ttl) = match remaining {
        CacheRemaining::Warm(secs) => (Warmth::Warm, Some(secs), WarmthTtl::of(ttl)),
        CacheRemaining::Cold => (Warmth::Cold, None, None),
        CacheRemaining::Unknown => (Warmth::Unknown, None, None),
    };
    let keep_alive = match warmth {
        Warmth::Warm | Warmth::Unknown => Some(
            state
                .engine
                .warm_line_keep_alive(thread_id)
                .await
                .map_err(ApiError::db)?,
        ),
        Warmth::Cold => None,
    };
    Ok(Json(CacheWarmth {
        warmth,
        remaining_secs,
        keep_alive: keep_alive.map(|status| {
            CacheKeepAliveResponse::for_request(status, &query, coding_agent.as_deref())
        }),
        ttl,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_agent_reasons_preserve_the_legacy_response() {
        for agent in ["codex", "pi"] {
            for generic_keep_alive_reason in [false, true] {
                let response = CacheKeepAliveResponse::for_request(
                    CacheKeepAliveStatus::not_kept(CacheKeepAliveNotKeptReason::UnsupportedAgent),
                    &CacheWarmthQuery {
                        generic_keep_alive_reason,
                    },
                    Some(agent),
                );
                let reason = if generic_keep_alive_reason {
                    "unsupported_agent"
                } else {
                    agent
                };
                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({"state": "not_kept", "reason": reason})
                );
            }
        }
    }

    #[test]
    fn other_statuses_keep_their_wire_shape() {
        let status = CacheKeepAliveStatus::not_kept(CacheKeepAliveNotKeptReason::Off);
        let expected = serde_json::to_value(&status).unwrap();
        let response = CacheKeepAliveResponse::for_request(
            status,
            &CacheWarmthQuery::default(),
            Some("codex"),
        );
        assert_eq!(serde_json::to_value(response).unwrap(), expected);
    }
}
