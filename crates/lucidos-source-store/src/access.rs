use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use crate::SourceStore;

/// Why the confirmed origin does not let Lucidos read it. It holds for the
/// workspace that asked, since another one can have its own credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessFinding {
    /// The origin asks to sign in, and the workspace has no credential for it.
    Missing,
    /// It does not accept the credential.
    Refused,
    /// It accepts the credential, and shows it no such repository.
    NoRepository,
}

/// What the origin said to a credential that the owner just entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessCheck {
    Works,
    Denied(AccessFinding),
    Unreachable,
    /// The confirmed address is another one now. Nothing was sent.
    AddressChanged,
}

pub struct OriginCredential {
    pub revision: String,
    pub forms: Vec<(String, String)>,
}

#[async_trait::async_trait]
pub trait OriginAccess: Send + Sync {
    async fn resolve(&self, confirmed_url: &str) -> Option<OriginCredential>;
}

tokio::task_local! {
    static ACCESS: (PathBuf, Arc<dyn OriginAccess>);
}

impl SourceStore {
    /// A spawned task or another checkout cannot inherit workspace credentials.
    pub async fn with_access<T>(
        &self,
        access: Arc<dyn OriginAccess>,
        operation: impl Future<Output = T>,
    ) -> T {
        ACCESS.scope((self.root.clone(), access), operation).await
    }

    pub(crate) fn access(&self) -> Option<Arc<dyn OriginAccess>> {
        ACCESS
            .try_with(|(root, access)| (root == &self.root).then(|| access.clone()))
            .ok()
            .flatten()
    }
}
