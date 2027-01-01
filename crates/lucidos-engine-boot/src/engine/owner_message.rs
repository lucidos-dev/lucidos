//! What only the owner can settle before a source install builds again: a
//! relaunch into the *source store*, or commits of `main` to review.

use std::path::PathBuf;
use std::sync::Arc;

use lucidos_core::engine::boot_types::PendingReview;
use lucidos_core::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_core::engine::git_ops;
use lucidos_core::engine::thread_events::MessageOrigin;
use lucidos_engine::engine::LucidosEngine;
use lucidos_source_store::{Finding, Review, SourceStore};

use super::build_source::BuildSource;
use super::engine_version::{
    build_covers_commit, build_id_commit, commit_is_strict_ancestor, BuildFailure,
    BuildFailureKind, EngineVersionExt,
};
use super::store_frontend::StoreFrontend;
use crate::engine_build::relaunch_needed;
use crate::paths::published_engine_exe;

pub(crate) async fn owner_message(engine: &LucidosEngine) -> Option<BuildFailure> {
    if crate::runtime::is_packaged() {
        return None;
    }
    match BuildSource::current().ok()? {
        BuildSource::Store(store) => {
            let main = checkout_main().await?;
            let record = store.record().ok()?;
            let review = record.review_of(&main)?;
            let mut message = review_message(review);
            if let (Some(pending), Some(origin), Some(landing)) = (
                &mut message.review,
                record.origin.as_ref(),
                engine.landing_service(),
            ) {
                pending.access = landing.origin_guide(&main, &origin.url);
            }
            message.remedy = relaunch_to_go_back(engine, review, store).await;
            Some(message)
        }
        BuildSource::Checkout(checkout) => {
            // The e2e harness builds in place, and its stack ends with the run.
            let owners = !cfg!(feature = "e2e-test-hooks")
                && !engine.machine_made_workspace
                && !crate::paths::path_is_in_cc_worktree(&checkout);
            owners.then(|| {
                relaunch_needed(&checkout, engine.workspace_path(), published_engine_exe())
            })
        }
    }
}

/// The log that explains the review `main` waits for, if it waits for one.
pub(crate) async fn review_log() -> Option<PathBuf> {
    let store = own_store()?;
    current_review(&store).await?;
    Some(store.review_log_path())
}

/// Whether `main` holds something the store has not judged. `again` asks about
/// a commit that waits already, too.
pub(crate) async fn main_needs_settling(again: bool) -> bool {
    let Some(store) = own_store() else {
        return false;
    };
    let (Some(main), Ok(record)) = (checkout_main().await, store.record()) else {
        return false;
    };
    main != record.trusted_main && (again || record.review_of(&main).is_none())
}

pub(crate) async fn trust_and_build(
    engine: &Arc<LucidosEngine>,
    commit: &str,
    actor: MessageOrigin,
) -> Result<(), String> {
    if let Some(store) = own_store() {
        let review = current_review(&store).await.filter(|r| r.main == commit);
        if let Some(review) = review {
            if let Some(command) = relaunch_to_go_back(engine, &review, store).await {
                return Err(format!(
                    "main went back to an older version, which only a relaunch builds: {command}"
                ));
            }
        }
    }
    engine.confirm_source_main(commit).await?;
    let trusted = SystemEvent::MainTrusted {
        repo: engine.repo_root().display().to_string(),
        commit: commit.to_string(),
        actor: Some(actor),
    };
    engine
        .event_bus
        .emit_or_log(BusEvent::System(trusted), "[SourceStore] MainTrusted")
        .await;
    build_after_review(engine).await;
    Ok(())
}

pub(crate) async fn build_after_review(engine: &Arc<LucidosEngine>) {
    engine.forget_head();
    if engine.source_behind_head().await {
        engine.join_or_start_background_rebuild();
    } else if let Some(frontend) = StoreFrontend::current() {
        frontend.build_if_nothing_else_does();
    }
}

/// The command that builds an older `main`, when the app cannot. A switch only
/// moves forward, so **Trust and build** would confirm it and then do nothing.
async fn relaunch_to_go_back(
    engine: &LucidosEngine,
    review: &Review,
    store: SourceStore,
) -> Option<String> {
    let running = build_id_commit(crate::build_identity().id);
    if !goes_back(review, running, &BuildSource::Store(store)).await {
        return None;
    }
    relaunch_needed(
        engine.repo_root(),
        engine.workspace_path(),
        published_engine_exe(),
    )
    .remedy
}

/// Whether `main` moved back to a version older than the running engine. An
/// engine that has not switched yet can be older than both.
async fn goes_back(review: &Review, running: Option<&str>, source: &BuildSource) -> bool {
    if !matches!(review.finding, Finding::Commits { total: 0, .. }) {
        return false;
    }
    match running {
        Some(running) => {
            commit_is_strict_ancestor(source, &review.main, running).await != Some(false)
                && build_covers_commit(running, &review.main, source).await != Some(true)
        }
        None => true,
    }
}

fn own_store() -> Option<SourceStore> {
    match BuildSource::current() {
        Ok(BuildSource::Store(store)) => Some(store),
        _ => None,
    }
}

async fn checkout_main() -> Option<String> {
    git_ops::branch_head_sha(&crate::paths::repo_root().ok()?, "main").await
}

async fn current_review(store: &SourceStore) -> Option<Review> {
    let main = checkout_main().await?;
    store.record().ok()?.review_of(&main).cloned()
}

fn review_message(review: &Review) -> BuildFailure {
    let (total, newest) = match &review.finding {
        Finding::Mismatch => {
            return BuildFailure::delivery(
                BuildFailureKind::SourceMismatch,
                "The source on disk does not match its commit.",
            )
        }
        Finding::Commits { total, newest } => (*total, newest),
    };
    BuildFailure {
        review: Some(Box::new(PendingReview {
            commit: review.main.clone(),
            access: None,
            total,
            newest: newest
                .iter()
                .map(|commit| format!("{} ({})", commit.subject, commit.author))
                .collect(),
        })),
        ..BuildFailure::delivery(
            BuildFailureKind::AwaitsReview,
            "main has commits to review before a build.",
        )
    }
}

#[cfg(test)]
#[path = "owner_message_tests.rs"]
mod tests;
