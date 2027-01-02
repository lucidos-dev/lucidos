//! Per-resource async locks for workspace operations. A guard names the key
//! it holds, so an operation that takes a guard can check that it acts on
//! that resource and no other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// One lockable resource. The string form is what Trash batches persist, so
/// it must stay stable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OperationKey(String);

impl OperationKey {
    pub fn workspace(id: &str) -> Self {
        Self(id.to_owned())
    }

    pub fn database(name: &str) -> Self {
        Self(format!("database:{name}"))
    }

    /// A Trash entry's resource key: a workspace id or a folder id.
    pub fn resource(key: &str) -> Self {
        Self(key.to_owned())
    }

    /// The one key every Trash purge holds. The colon keeps it apart from
    /// every workspace id, so a workspace named "Empty Trash" cannot alias it.
    pub fn empty_trash() -> Self {
        Self("trash:empty".to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A confirmation batch. Its guard is a separate type, so it can never stand
/// in for a resource guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchKey(String);

impl BatchKey {
    pub fn cleanup(id: &str) -> Self {
        Self(format!("cleanup-batch:{id}"))
    }

    pub fn empty_trash(id: &str) -> Self {
        Self(format!("empty-trash:{id}"))
    }
}

#[derive(Default)]
pub struct OperationLocks {
    held: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl OperationLocks {
    pub async fn lock(&self, key: OperationKey) -> OperationGuard {
        let held = self.mutex(&key.0).lock_owned().await;
        OperationGuard {
            key,
            held: Arc::new(held),
        }
    }

    /// Returns at once: `None` while another caller holds `key`.
    pub fn try_lock(&self, key: OperationKey) -> Option<OperationGuard> {
        let held = self.mutex(&key.0).try_lock_owned().ok()?;
        Some(OperationGuard {
            key,
            held: Arc::new(held),
        })
    }

    pub async fn lock_batch(&self, key: BatchKey) -> BatchGuard {
        BatchGuard {
            _held: self.mutex(&key.0).lock_owned().await,
        }
    }

    fn mutex(&self, key: &str) -> Arc<AsyncMutex<()>> {
        self.held
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }
}

/// Proof that the caller holds one resource's operation lock.
#[must_use = "the lock is released when the guard drops"]
pub struct OperationGuard {
    key: OperationKey,
    held: Arc<OwnedMutexGuard<()>>,
}

impl OperationGuard {
    /// A second handle on the same held lock, for a blocking worker. The lock
    /// stays held until every handle drops.
    pub fn share(&self) -> Self {
        Self {
            key: self.key.clone(),
            held: self.held.clone(),
        }
    }

    pub fn key(&self) -> &OperationKey {
        &self.key
    }

    /// Refuses unless this guard holds `key`.
    pub fn require(&self, key: &OperationKey) -> Result<(), BoxError> {
        if self.key == *key {
            Ok(())
        } else {
            Err(format!(
                "operation lock for {} cannot guard {}",
                self.key.as_str(),
                key.as_str()
            )
            .into())
        }
    }
}

#[must_use = "the lock is released when the guard drops"]
pub struct BatchGuard {
    _held: OwnedMutexGuard<()>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn try_lock_returns_at_once_while_the_key_is_held() {
        let locks = OperationLocks::default();
        let held = locks.lock(OperationKey::workspace("a")).await;
        let started = std::time::Instant::now();
        assert!(locks.try_lock(OperationKey::workspace("a")).is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(locks.try_lock(OperationKey::workspace("b")).is_some());
        drop(held);
        assert!(locks.try_lock(OperationKey::workspace("a")).is_some());
    }

    #[tokio::test]
    async fn a_guard_names_its_key_and_refuses_another() {
        let locks = OperationLocks::default();
        let guard = locks.lock(OperationKey::database("db_a")).await;
        assert_eq!(guard.key().as_str(), "database:db_a");
        assert!(guard.require(&OperationKey::database("db_a")).is_ok());
        assert!(guard.require(&OperationKey::database("db_b")).is_err());
        assert!(guard.require(&OperationKey::workspace("db_a")).is_err());
    }

    #[tokio::test]
    async fn lock_waits_for_the_holder() {
        let locks = Arc::new(OperationLocks::default());
        let held = locks.lock(OperationKey::empty_trash()).await;
        let waiter = tokio::spawn({
            let locks = locks.clone();
            async move { locks.lock(OperationKey::empty_trash()).await.key().clone() }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(held);
        assert_eq!(waiter.await.unwrap(), OperationKey::empty_trash());
    }

    #[tokio::test]
    async fn a_shared_guard_holds_the_lock_until_every_handle_drops() {
        let locks = OperationLocks::default();
        let guard = locks.lock(OperationKey::workspace("a")).await;
        let worker = guard.share();
        drop(guard);
        assert!(locks.try_lock(OperationKey::workspace("a")).is_none());
        assert_eq!(worker.key(), &OperationKey::workspace("a"));
        drop(worker);
        assert!(locks.try_lock(OperationKey::workspace("a")).is_some());
    }

    #[tokio::test]
    async fn no_workspace_id_aliases_the_empty_trash_key() {
        let locks = OperationLocks::default();
        let _trash = locks.lock(OperationKey::empty_trash()).await;
        let id = lucidos_gateway_constants::slugify("Empty Trash");
        assert!(lucidos_gateway_constants::is_valid_workspace_id(&id));
        assert!(locks.try_lock(OperationKey::workspace(&id)).is_some());
    }

    #[tokio::test]
    async fn a_batch_lock_is_apart_from_resource_locks() {
        let locks = OperationLocks::default();
        let _batch = locks.lock_batch(BatchKey::empty_trash("x")).await;
        assert!(locks.try_lock(OperationKey::empty_trash()).is_some());
        assert!(locks.try_lock(OperationKey::workspace("x")).is_some());
    }
}
