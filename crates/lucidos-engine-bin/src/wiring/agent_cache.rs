use std::time::{Duration, SystemTime};

use lucidos_engine::runtime::spawn_env::prune_idle_agent_sccache_dirs;

pub fn spawn_pruner() {
    let Some(root) = lucidos_engine::paths::user_cache_root() else {
        return;
    };
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        loop {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || {
                prune_idle_agent_sccache_dirs(&root, SystemTime::now())
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => lucidos_engine::log_legacy!("[SccachePrune] {error}"),
                Err(error) => lucidos_engine::log_legacy!("[SccachePrune] {error}"),
            }
            tokio::time::sleep(Duration::from_hours(24)).await;
        }
    });
}
