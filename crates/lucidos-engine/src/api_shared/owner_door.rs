use super::actor::NOT_ATTESTED_AS_OWNER;
use super::error::ApiError;
use crate::engine::thread_events::SpawnVerdict;
use axum::http::StatusCode;

pub fn unattested() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, NOT_ATTESTED_AS_OWNER).with_reason("not_attested_as_owner")
}

pub fn require_allowed_spawn(
    verdict: &SpawnVerdict,
    require_attestation: bool,
) -> Result<(), ApiError> {
    match verdict {
        SpawnVerdict::Allowed => Ok(()),
        SpawnVerdict::Refused { reason } => Err(ApiError::new(StatusCode::FORBIDDEN, reason)),
        SpawnVerdict::Unattested if require_attestation => Err(unattested()),
        SpawnVerdict::Unattested => Ok(()),
    }
}

pub const UNATTESTED_CARD_ANSWER: &str =
    "A card in Lucidos is answered by the workspace owner, and this request does not prove \
     it came from them. A device id or the machine-local token is a claim any local process \
     can make. Answer the card in the Lucidos app instead.";
