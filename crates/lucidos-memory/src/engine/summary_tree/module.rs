//! The *memory module* switch and the memory view budgets (ADR 0362).
//!
//! `memory_module` picks Classic or Tree per workspace. A turn takes the Tree
//! path only once the workspace is ready: its workspace tree and its recently
//! active threads are built (I7). Older threads fill in after. Every read here
//! is total. An unreadable module or ready flag resolves to Classic, because
//! Classic spends nothing. An unreadable view size resolves to its default.

use sqlx::PgPool;

pub use crate::engine::thread_events::tree_backfill::BackfillProgress;
pub use lucidos_core::ports::memory::{MemoryModule, Surface, TreeBackfill, ViewBudgets};

/// Whether the workspace runs Tree, ready or not: what keeps the compactor
/// running.
pub(crate) async fn tree_chosen(pool: &PgPool) -> bool {
    MemoryModule::chosen(pool).await == MemoryModule::Tree
}

/// Whether a turn takes the Tree path: the workspace chose Tree, and the ready
/// flag is set.
pub async fn tree_ready(pool: &PgPool) -> bool {
    if !tree_chosen(pool).await {
        return false;
    }
    match super::store::is_ready(pool).await {
        Ok(ready) => ready,
        Err(e) => {
            log_legacy!(
                "[SummaryTree] Failed to read the ready flag: {}. Staying on Classic",
                e
            );
            false
        }
    }
}

/// The backfill state, from the preference, the ready flag and the
/// compactor's count. Unlike [`tree_ready`] it reports a failed read.
pub(crate) async fn tree_backfill(
    pool: &PgPool,
    runtime: &super::Runtime,
) -> Result<TreeBackfill, Box<dyn std::error::Error + Send + Sync>> {
    if MemoryModule::stored(pool).await? != Some(MemoryModule::Tree) {
        return Ok(TreeBackfill::Off {
            started: super::store::has_nodes(pool).await?,
        });
    }
    if super::store::is_ready(pool).await? {
        return Ok(TreeBackfill::Ready {
            filling: runtime.backfill_progress(),
        });
    }
    Ok(TreeBackfill::Running {
        progress: runtime.backfill_progress().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::prefs::{self, parse_model_caps};
    use lucidos_core::ports::memory::model_cap;

    #[test]
    fn only_tree_selects_tree() {
        assert_eq!(MemoryModule::from_pref(None), MemoryModule::Classic);
        assert_eq!(
            MemoryModule::from_pref(Some("bogus")),
            MemoryModule::Classic
        );
        assert_eq!(
            MemoryModule::from_pref(Some("classic")),
            MemoryModule::Classic
        );
        assert_eq!(MemoryModule::from_pref(Some("tree")), MemoryModule::Tree);
    }

    /// Nothing spends on Tree before someone chooses it: a workspace that
    /// stores no module runs Classic, and its choice reads as unset.
    #[tokio::test]
    async fn an_unset_module_runs_classic() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        assert_eq!(MemoryModule::stored(&pool).await.unwrap(), None);
        assert_eq!(MemoryModule::chosen(&pool).await, MemoryModule::Classic);
        assert!(!tree_chosen(&pool).await);
        assert!(!tree_ready(&pool).await);

        crate::test_support::seed_preference(&pool, prefs::MEMORY_MODULE.key(), "tree")
            .await
            .unwrap();
        assert_eq!(
            MemoryModule::stored(&pool).await.unwrap(),
            Some(MemoryModule::Tree)
        );
        assert!(tree_chosen(&pool).await);
        crate::test_support::teardown_test_db(&db_name).await;
    }

    /// I6: a surface with no preference row set resolves to the preference
    /// catalog's default for its key, the only place that default is written.
    #[tokio::test]
    async fn each_surface_resolves_to_its_catalog_default() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        for surface in [
            Surface::Home,
            Surface::Chat,
            Surface::Trigger,
            Surface::CodingAgent,
        ] {
            let expected = surface.workspace_view_bytes().default_number() as usize;
            let budgets = ViewBudgets::resolve(&pool, surface, None).await;
            assert_eq!(budgets.workspace, expected, "{surface:?}");
        }
        let expected_thread = prefs::THREAD_VIEW_BYTES.default_number() as usize;
        let budgets = ViewBudgets::resolve(&pool, Surface::Home, None).await;
        assert_eq!(budgets.thread, expected_thread);
        crate::test_support::teardown_test_db(&db_name).await;
    }

    /// I6: a per-model cap lowers both views, and only for that model.
    #[test]
    fn a_model_cap_lowers_both_views_for_that_model_only() {
        let caps = Some("claude-haiku-4-5=8192, gpt-5-mini = 4096");
        let haiku = ViewBudgets::from_parts(65_536, 65_536, caps, Some("claude-haiku-4-5"));
        assert_eq!(
            haiku,
            ViewBudgets {
                workspace: 8192,
                thread: 8192
            }
        );
        let other = ViewBudgets::from_parts(16_384, 65_536, caps, Some("claude-opus-5"));
        assert_eq!(
            other,
            ViewBudgets {
                workspace: 16_384,
                thread: 65_536
            }
        );
        let small = ViewBudgets::from_parts(2_000, 65_536, caps, Some("gpt-5-mini"));
        assert_eq!(
            small,
            ViewBudgets {
                workspace: 2_000,
                thread: 4096
            }
        );
    }

    #[test]
    fn a_context_suffix_still_matches_its_model() {
        assert_eq!(
            model_cap("claude-opus-5-5=1000", "claude-opus-5-5[1m]"),
            Some(1000)
        );
    }

    #[test]
    fn a_small_window_halves_its_limit_between_the_views() {
        let budgets = ViewBudgets {
            workspace: 65_536,
            thread: 65_536,
        }
        .within(40_000);
        assert_eq!(
            budgets,
            ViewBudgets {
                workspace: 20_000,
                thread: 20_000
            }
        );
        let roomy = ViewBudgets {
            workspace: 16_384,
            thread: 65_536,
        }
        .within(usize::MAX);
        assert_eq!(
            roomy,
            ViewBudgets {
                workspace: 16_384,
                thread: 65_536
            }
        );
    }

    #[test]
    fn malformed_caps_are_refused() {
        assert!(parse_model_caps("").unwrap().is_empty());
        assert!(parse_model_caps("model").is_err());
        assert!(parse_model_caps("=12").is_err());
        assert!(parse_model_caps("m=lots").is_err());
    }
}
