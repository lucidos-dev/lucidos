//! INVARIANT: Renewing a sign-in whose provider rotates the refresh token, so that
//! cancelling the caller cannot lose the rotated token.
//!
//! Once the token request is handed to [`renew_detached`], it runs on a
//! spawned task that owns the refresh lock. Dropping the caller detaches the
//! task without aborting it, so the outcome is still stored, revoked or
//! forgotten. A process crash or runtime shutdown between the gateway's reply
//! and the commit stays a residual: the new tokens only ever existed in memory.
//! See `docs/plans/2026-12-24-cancellation-safe-token-renewal.md`.

use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use sqlx::{PgPool, Postgres, Transaction};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// INVARIANT: Serialises refreshes of one sign-in. Every token source for that sign-in
/// shares one: a provider rebuild makes a new source while turns on the old
/// one still run.
pub type RefreshLock = tokio::sync::Mutex<()>;

pub(crate) type RefreshGuard = tokio::sync::OwnedMutexGuard<()>;

/// Backoff before the second and third write attempts.
const WRITE_BACKOFF: [Duration; 2] = [Duration::from_millis(250), Duration::from_millis(750)];

/// INVARIANT: How long the renewal task may hold the refresh lock past the send. The
/// engine pool waits up to 60 s for a connection. `FOR UPDATE` has no deadline
/// of its own, so these are what bound the hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RenewalBudget {
    /// Every write attempt, or the terminal-refusal transaction.
    pub write: Duration,
    /// Each read the renewal makes after the writes: the locking read that
    /// settles an ambiguous write, the commit status of an ambiguous refusal,
    /// and the held tokens left out of a revocation.
    pub check: Duration,
}

impl Default for RenewalBudget {
    fn default() -> Self {
        Self {
            write: Duration::from_secs(10),
            check: Duration::from_secs(5),
        }
    }
}

/// The stored account row, judged against one grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowState {
    /// The row holds every field the grant writes.
    AlreadyStored,
    /// The row still holds the spent refresh token.
    Spent,
    /// No row, another issuer, or another sign-in.
    Superseded,
}

/// What one write attempt did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteOutcome {
    Stored,
    AlreadyStored,
    Superseded,
}

/// What became of a grant once the write phase is over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Persisted {
    Stored,
    /// INVARIANT: Definitely not stored, so the grant's unheld tokens may be revoked.
    /// `failure` is the last write error, `None` when a newer sign-in won.
    Unkept {
        failure: Option<String>,
    },
    /// The write may have landed. Revoking could end the stored sign-in.
    Unknown {
        failure: String,
    },
}

/// INVARIANT: The refresh lock as the renewal task holds it: until the work ends,
/// or until the work calls [`HeldLock::release`] once nothing it still does
/// needs the lock. Dropping a clone never frees it.
pub(crate) struct HeldLock<G = RefreshGuard>(Arc<std::sync::Mutex<Option<G>>>);

impl<G> Clone for HeldLock<G> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<G> HeldLock<G> {
    pub(crate) fn release(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// INVARIANT: Run `work` on a task the caller cannot cancel. The task holds `guard`
/// until the work ends or releases it, so no other renewal starts
/// meanwhile. A panic is reported without its payload, which could hold a
/// token.
pub(crate) async fn renew_detached<G, T, F, Fut>(guard: G, work: F) -> Result<T, BoxError>
where
    G: Send + 'static,
    T: Send + 'static,
    F: FnOnce(HeldLock<G>) -> Fut,
    Fut: Future<Output = Result<T, BoxError>> + Send + 'static,
{
    let held = HeldLock(Arc::new(std::sync::Mutex::new(Some(guard))));
    let renewal = work(held.clone());
    tokio::spawn(async move {
        let outcome = renewal.await;
        held.release();
        outcome
    })
    .await
    .map_err(|_| BoxError::from("The sign-in renewal stopped unexpectedly"))?
}

/// INVARIANT: Store a grant: up to three attempts within the write budget, retrying
/// only an error. An error or a timeout may hide a landed commit, so the
/// locking `check` then settles the outcome. It never retries a `Superseded`.
pub(crate) async fn persist_with_retry<W, WFut, C, CFut>(
    budget: RenewalBudget,
    mut write: W,
    check: C,
) -> Persisted
where
    W: FnMut() -> WFut,
    WFut: Future<Output = Result<WriteOutcome, sqlx::Error>>,
    C: FnOnce() -> CFut,
    CFut: Future<Output = Result<RowState, sqlx::Error>>,
{
    let mut last_error = String::from("the write did not finish in time");
    let attempts = tokio::time::timeout(budget.write, async {
        for backoff in WRITE_BACKOFF.iter().map(Some).chain([None]) {
            match write().await {
                Ok(WriteOutcome::Stored | WriteOutcome::AlreadyStored) => {
                    return Some(Persisted::Stored)
                }
                Ok(WriteOutcome::Superseded) => return Some(Persisted::Unkept { failure: None }),
                Err(e) => last_error = e.to_string(),
            }
            if let Some(backoff) = backoff {
                tokio::time::sleep(*backoff).await;
            }
        }
        None
    })
    .await;
    if let Ok(Some(settled)) = attempts {
        return settled;
    }
    match tokio::time::timeout(budget.check, check()).await {
        Ok(Ok(RowState::AlreadyStored)) => Persisted::Stored,
        Ok(Ok(RowState::Spent | RowState::Superseded)) => Persisted::Unkept {
            failure: Some(last_error),
        },
        Ok(Err(e)) => Persisted::Unknown {
            failure: format!("{last_error}; checking it failed too: {e}"),
        },
        Err(_) => Persisted::Unknown {
            failure: format!("{last_error}; checking it did not finish in time"),
        },
    }
}

/// A transaction's id, read just before `COMMIT`, so its fate can be asked
/// for once the connection that ran it is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TransactionId(i64);

impl TransactionId {
    /// INVARIANT: Whether the transaction committed: `Some(false)` once it rolled back,
    /// `None` when Postgres no longer knows. Waits while it is still in flight, so
    /// the caller bounds the wait. Only this transaction's own outcome counts, so a
    /// concurrent change to the same row is never taken for it.
    async fn committed(self, pool: &PgPool) -> Result<Option<bool>, sqlx::Error> {
        loop {
            let status: Option<String> = sqlx::query_scalar("SELECT txid_status($1)")
                .bind(self.0)
                .fetch_one(pool)
                .await?;
            match status.as_deref() {
                Some("committed") => return Ok(Some(true)),
                Some("aborted") => return Ok(Some(false)),
                Some(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                None => return Ok(None),
            }
        }
    }
}

/// Records the id of a transaction that reached `COMMIT`. Before that point a
/// failure changed nothing; at or after it the change may have landed.
#[derive(Default)]
pub(crate) struct CommitProbe(OnceLock<TransactionId>);

impl CommitProbe {
    pub(crate) async fn commit(
        &self,
        mut tx: Transaction<'_, Postgres>,
    ) -> Result<(), sqlx::Error> {
        let id = transaction_id(&mut tx).await?;
        let _ = self.0.set(id);
        tx.commit().await
    }

    fn reached(&self) -> Option<TransactionId> {
        self.0.get().copied()
    }
}

async fn transaction_id(tx: &mut Transaction<'_, Postgres>) -> Result<TransactionId, sqlx::Error> {
    let id: i64 = sqlx::query_scalar("SELECT txid_current()")
        .fetch_one(&mut **tx)
        .await?;
    Ok(TransactionId(id))
}

/// A transaction that has its id but has not ended, for a test to commit or
/// roll back.
#[cfg(test)]
pub(crate) async fn open_transaction(
    pool: &PgPool,
) -> (Transaction<'static, Postgres>, TransactionId) {
    let mut tx = pool.begin().await.unwrap();
    let id = transaction_id(&mut tx).await.unwrap();
    (tx, id)
}

/// The result of a transaction run within a budget.
#[derive(Debug)]
pub(crate) enum Bounded<T> {
    Done(T),
    /// INVARIANT: Failed before `COMMIT`: nothing changed.
    Unchanged(String),
    /// Failed at or after `COMMIT`: the transaction may have committed.
    Ambiguous(String, TransactionId),
}

/// INVARIANT: Run one transaction within `limit`. It must commit through the given
/// probe, so a failure can tell "changed nothing" from "may have landed".
pub(crate) async fn bounded_transaction<T, F, Fut>(limit: Duration, transaction: F) -> Bounded<T>
where
    F: FnOnce(Arc<CommitProbe>) -> Fut,
    Fut: Future<Output = Result<T, sqlx::Error>>,
{
    let probe = Arc::new(CommitProbe::default());
    let failure = match tokio::time::timeout(limit, transaction(probe.clone())).await {
        Ok(Ok(done)) => return Bounded::Done(done),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "the transaction did not finish in time".to_string(),
    };
    match probe.reached() {
        Some(id) => Bounded::Ambiguous(failure, id),
        None => Bounded::Unchanged(failure),
    }
}

/// INVARIANT: Whether an ambiguous transaction committed, asked within `limit`. A
/// failure, a timeout or an id Postgres no longer knows is `None`: unsure.
pub(crate) async fn settle_commit(
    pool: &PgPool,
    id: TransactionId,
    limit: Duration,
) -> Option<bool> {
    match tokio::time::timeout(limit, id.committed(pool)).await {
        Ok(Ok(committed)) => committed,
        Ok(Err(_)) | Err(_) => None,
    }
}

/// INVARIANT: Begin a transaction whose row locks give up after 2 s, so a held row
/// cannot stall a renewal past its budget.
pub(crate) async fn begin_bounded(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// INVARIANT: `token`, unless the stored sign-in still holds it. A gateway may reuse an
/// access token or echo the refresh token, and revoking that would end the
/// sign-in Lucidos kept.
pub(crate) fn unheld(token: Option<String>, held: &[Option<&str>]) -> Option<String> {
    token.filter(|token| !held.contains(&Some(token.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn budget() -> RenewalBudget {
        RenewalBudget {
            write: Duration::from_secs(5),
            check: Duration::from_secs(1),
        }
    }

    fn failure() -> sqlx::Error {
        sqlx::Error::Protocol("connection reset".into())
    }

    #[tokio::test]
    async fn a_dropped_caller_does_not_cancel_the_work_or_free_the_lock() {
        let lock = Arc::new(RefreshLock::default());
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let (finished_tx, finished) = tokio::sync::oneshot::channel();
        let guard = lock.clone().lock_owned().await;
        let caller = tokio::spawn(renew_detached(guard, move |_guard| async move {
            started_tx.send(()).unwrap();
            released.await.unwrap();
            finished_tx.send(()).unwrap();
            Ok(())
        }));
        started.await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(lock.try_lock().is_err(), "the task still holds the lock");
        release.send(()).unwrap();
        finished.await.unwrap();
        let _next = tokio::time::timeout(Duration::from_secs(1), lock.lock())
            .await
            .expect("the lock is free once the work ends");
    }

    #[tokio::test]
    async fn the_work_may_free_the_lock_before_it_ends() {
        let lock = Arc::new(RefreshLock::default());
        let guard = lock.clone().lock_owned().await;
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let caller = tokio::spawn(renew_detached(guard, move |held| async move {
            held.release();
            released.await.unwrap();
            Ok(())
        }));
        let _next = tokio::time::timeout(Duration::from_secs(1), lock.lock())
            .await
            .expect("freed before the work ends");
        release.send(()).unwrap();
        caller.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn work_dropped_before_its_first_poll_still_runs() {
        use futures::FutureExt as _;
        let lock = Arc::new(RefreshLock::default());
        let guard = lock.clone().lock_owned().await;
        let (finished_tx, finished) = tokio::sync::oneshot::channel();
        let caller = renew_detached(guard, move |_held| async move {
            finished_tx.send(()).unwrap();
            Ok(())
        });
        assert!(caller.now_or_never().is_none(), "spawned, then dropped");
        tokio::time::timeout(Duration::from_secs(1), finished)
            .await
            .expect("the handed-off work runs anyway")
            .unwrap();
    }

    #[tokio::test]
    async fn a_panic_reports_no_payload() {
        let lock = Arc::new(RefreshLock::default());
        let guard = lock.clone().lock_owned().await;
        let err = renew_detached(guard, |_guard| async move {
            if true {
                panic!("secret-refresh");
            }
            Ok(())
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(!err.contains("secret"), "{err}");
        assert!(lock.try_lock().is_ok(), "a panic frees the lock");
    }

    async fn persist(
        outcomes: Vec<Result<WriteOutcome, sqlx::Error>>,
        check: Result<RowState, sqlx::Error>,
    ) -> (Persisted, usize, bool) {
        let calls = AtomicUsize::new(0);
        let checked = AtomicBool::new(false);
        let outcomes = std::sync::Mutex::new(outcomes.into_iter());
        let persisted = persist_with_retry(
            budget(),
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                let next = outcomes.lock().unwrap().next().unwrap();
                async move { next }
            },
            || {
                checked.store(true, Ordering::SeqCst);
                async move { check }
            },
        )
        .await;
        (
            persisted,
            calls.load(Ordering::SeqCst),
            checked.load(Ordering::SeqCst),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn two_failures_then_a_write_store_after_three_attempts() {
        let (persisted, calls, checked) = persist(
            vec![Err(failure()), Err(failure()), Ok(WriteOutcome::Stored)],
            Ok(RowState::Spent),
        )
        .await;
        assert_eq!((persisted, calls, checked), (Persisted::Stored, 3, false));
    }

    #[tokio::test(start_paused = true)]
    async fn a_superseded_write_is_never_retried() {
        let (persisted, calls, checked) =
            persist(vec![Ok(WriteOutcome::Superseded)], Ok(RowState::Spent)).await;
        assert_eq!(
            (persisted, calls, checked),
            (Persisted::Unkept { failure: None }, 1, false)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_already_stored_write_is_stored() {
        let (persisted, calls, _) =
            persist(vec![Ok(WriteOutcome::AlreadyStored)], Ok(RowState::Spent)).await;
        assert_eq!((persisted, calls), (Persisted::Stored, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn three_failures_leave_the_check_to_decide() {
        let failures = || vec![Err(failure()), Err(failure()), Err(failure())];
        let (stored, calls, checked) = persist(failures(), Ok(RowState::AlreadyStored)).await;
        assert_eq!((stored, calls, checked), (Persisted::Stored, 3, true));

        for state in [RowState::Spent, RowState::Superseded] {
            let (persisted, _, _) = persist(failures(), Ok(state)).await;
            let Persisted::Unkept {
                failure: Some(failure),
            } = persisted
            else {
                panic!("{state:?}: {persisted:?}");
            };
            assert!(failure.contains("connection reset"), "{failure}");
        }

        let (unknown, _, _) = persist(failures(), Err(failure())).await;
        assert!(matches!(unknown, Persisted::Unknown { .. }), "{unknown:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_past_the_budget_leaves_the_check_to_decide() {
        let persisted = persist_with_retry(
            budget(),
            std::future::pending::<Result<WriteOutcome, sqlx::Error>>,
            || async { Ok(RowState::AlreadyStored) },
        )
        .await;
        assert_eq!(persisted, Persisted::Stored);

        let persisted = persist_with_retry(
            budget(),
            std::future::pending::<Result<WriteOutcome, sqlx::Error>>,
            std::future::pending::<Result<RowState, sqlx::Error>>,
        )
        .await;
        assert!(
            matches!(persisted, Persisted::Unknown { .. }),
            "{persisted:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_before_commit_changed_nothing_and_one_after_may_have_landed() {
        let before = bounded_transaction(Duration::from_secs(1), |_probe| async {
            Err::<(), _>(failure())
        })
        .await;
        assert!(matches!(before, Bounded::Unchanged(_)), "{before:?}");

        let after = bounded_transaction(Duration::from_secs(1), |probe| async move {
            probe.0.set(TransactionId(7)).unwrap();
            Err::<(), _>(failure())
        })
        .await;
        assert!(
            matches!(after, Bounded::Ambiguous(_, TransactionId(7))),
            "{after:?}"
        );

        let timed_out = bounded_transaction(Duration::from_secs(1), |probe| async move {
            probe.0.set(TransactionId(8)).unwrap();
            std::future::pending::<Result<(), sqlx::Error>>().await
        })
        .await;
        assert!(
            matches!(timed_out, Bounded::Ambiguous(_, TransactionId(8))),
            "{timed_out:?}"
        );

        let done = bounded_transaction(Duration::from_secs(1), |_probe| async { Ok(7) }).await;
        assert!(matches!(done, Bounded::Done(7)), "{done:?}");
    }

    #[test]
    fn a_token_the_sign_in_still_holds_is_not_revoked() {
        let held = [Some("access"), Some("refresh")];
        assert_eq!(unheld(Some("access".into()), &held), None);
        assert_eq!(unheld(Some("refresh".into()), &held), None);
        assert_eq!(unheld(Some("new".into()), &held).as_deref(), Some("new"));
        assert_eq!(unheld(None, &held), None);
        assert_eq!(unheld(Some("new".into()), &[None]).as_deref(), Some("new"));
    }
}
