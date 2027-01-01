//! Empty Trash orchestration: the batch, Trash and resource locks around the
//! storage data operations in `trash_actions`.

use crate::server::GatewayState;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::operation_lock::{BatchKey, OperationKey};
use lucidos_gateway_base::BoxError;
use lucidos_gateway_storage::trash_actions::{self, EmptyBatch, LoadError};

impl GatewayState {
    pub(crate) async fn freeze_empty_trash(&self) -> Result<EmptyBatch, ApiError> {
        let app_data = self.app_data().clone();
        tokio::task::spawn_blocking(move || trash_actions::freeze(&app_data))
            .await
            .map_err(|e| ApiError::conflict(e.to_string()))?
            .map_err(|e| ApiError::conflict(e.to_string()))
    }

    pub(crate) async fn confirm_empty_trash(
        &self,
        id: &str,
        phrase: &str,
    ) -> Result<EmptyBatch, ApiError> {
        let failure = |e: BoxError| ApiError::conflict(e.to_string());
        let _review = self.cleanup_review_mutation();
        let _batch = self.batch_operation(BatchKey::empty_trash(id)).await;
        let mut trash = self.operation(OperationKey::empty_trash()).await;
        let (mut batch, root) = match trash_actions::load_confirmed(self.app_data(), id, phrase) {
            Ok(loaded) => loaded,
            Err(LoadError::Mismatch) => {
                return Err(ApiError::bad_request("confirmation does not match"))
            }
            Err(LoadError::Failed(error)) => return Err(failure(error)),
        };
        for member in batch.pending() {
            let resource = match member.resource_key() {
                Some(key) => Some(self.operation(key).await),
                None => None,
            };
            let app_data = self.app_data().clone();
            let purged = member.clone();
            let (held, result) = tokio::task::spawn_blocking(move || {
                let result = trash_actions::purge(&app_data, &purged, &trash, resource.as_ref());
                (trash, result)
            })
            .await
            .map_err(|e| ApiError::conflict(e.to_string()))?;
            trash = held;
            trash_actions::record(&mut batch, &root, &member.id, result).map_err(failure)?;
        }
        Ok(batch)
    }
}

#[cfg(test)]
#[path = "trash_flow_wiring_tests.rs"]
mod wiring_tests;
