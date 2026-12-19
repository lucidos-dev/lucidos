pub use super::*;

mod tests {
    use super::*;

    async fn body_of(e: ApiError) -> serde_json::Value {
        let bytes = axum::body::to_bytes(e.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn a_bare_status_carries_its_canonical_phrase_as_the_message() {
        assert_eq!(
            body_of(ApiError::from(StatusCode::CONFLICT)).await,
            serde_json::json!({ "error": "Conflict" })
        );
    }

    #[tokio::test]
    async fn a_reason_is_added_only_when_set() {
        assert_eq!(
            body_of(ApiError::new(StatusCode::CONFLICT, "busy")).await,
            serde_json::json!({ "error": "busy" })
        );
        assert_eq!(
            body_of(ApiError::new(StatusCode::CONFLICT, "busy").with_reason("apply_in_progress"))
                .await,
            serde_json::json!({ "error": "busy", "reason": "apply_in_progress" })
        );
    }

    #[test]
    fn bare_status_carries_its_canonical_reason() {
        let err: ApiError = StatusCode::CONFLICT.into();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.message, "Conflict");
    }

    #[test]
    fn an_explicit_message_is_never_replaced_by_the_canonical_one() {
        let err = ApiError::new(
            StatusCode::CONFLICT,
            "Thread is locked to coding-agent mode",
        );
        assert_eq!(err.message, "Thread is locked to coding-agent mode");
    }
}
