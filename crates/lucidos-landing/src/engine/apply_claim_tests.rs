use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use crate::engine::change_ops::apply_claim::ApplyClaims;

#[tokio::test]
async fn a_running_apply_refuses_a_second_apply_of_the_same_change() {
    let claims = Arc::new(ApplyClaims::default());
    let change = Uuid::new_v4();
    let a_claimed = Arc::new(tokio::sync::Barrier::new(2));
    let b_done = Arc::new(tokio::sync::Barrier::new(2));

    let apply_a = tokio::spawn({
        let (claims, a_claimed, b_done) = (claims.clone(), a_claimed.clone(), b_done.clone());
        async move {
            let claim = claims.try_claim(change);
            a_claimed.wait().await;
            b_done.wait().await;
            claim.is_some()
        }
    });
    let apply_b = tokio::spawn({
        let claims = claims.clone();
        async move {
            a_claimed.wait().await;
            let claimed = claims.try_claim(change).is_some();
            b_done.wait().await;
            claimed
        }
    });

    assert!(apply_a.await.unwrap());
    assert!(!apply_b.await.unwrap(), "the second apply waits its turn");
    assert!(
        claims.try_claim(change).is_some(),
        "the change is free once the first apply lets go"
    );
}

#[test]
fn is_held_follows_the_claim_and_its_handoff() {
    let claims = Arc::new(ApplyClaims::default());
    let change = Uuid::new_v4();
    assert!(!claims.is_held(change));
    let claim = claims.try_claim(change).expect("free change");
    assert!(claims.is_held(change));
    let flag = Arc::new(AtomicBool::new(false));
    claim.carried_by_session(flag.clone());
    assert!(claims.is_held(change));
    flag.store(true, Ordering::Release);
    assert!(!claims.is_held(change));
    flag.store(false, Ordering::Release);
    drop(claim);
    assert!(!claims.is_held(change));
}

#[test]
fn a_continuation_takes_over_the_claim_of_a_run_that_handed_off() {
    let claims = Arc::new(ApplyClaims::default());
    let change = Uuid::new_v4();
    let wedged = claims.try_claim(change).unwrap();
    let handed_off = Arc::new(AtomicBool::new(false));
    wedged.carried_by_session(handed_off.clone());
    assert!(
        claims.try_claim(change).is_none(),
        "still carrying the duty"
    );

    handed_off.store(true, Ordering::Release);
    let continuation = claims.try_claim(change).expect("the duty moved on");
    drop(wedged);
    assert!(
        claims.try_claim(change).is_none(),
        "the wedged run's drop does not release the continuation's claim"
    );
    drop(continuation);
    assert!(claims.try_claim(change).is_some());
}

#[test]
fn a_release_the_lane_waited_on_tells_the_lane() {
    let claims = Arc::new(ApplyClaims::default());
    let told = Arc::new(Mutex::new(Vec::new()));
    claims.on_lane_wait_release({
        let told = told.clone();
        move |change| told.lock().unwrap().push(change)
    });
    let change = Uuid::new_v4();

    drop(claims.try_claim(change).unwrap());
    assert!(told.lock().unwrap().is_empty(), "the lane never waited");

    let refused_apply = claims.try_claim(change).unwrap();
    assert!(claims.try_claim_for_lane(change).is_none());
    drop(refused_apply);
    assert_eq!(*told.lock().unwrap(), vec![change]);

    let lane = claims.try_claim_for_lane(change).expect("free again");
    assert!(claims.try_claim(change).is_none());
    drop(lane);
    assert_eq!(
        *told.lock().unwrap(),
        vec![change],
        "the lane's own goes quietly"
    );
}

#[test]
fn a_continuation_owes_the_lane_the_release() {
    let claims = Arc::new(ApplyClaims::default());
    let told = Arc::new(Mutex::new(Vec::new()));
    claims.on_lane_wait_release({
        let told = told.clone();
        move |change| told.lock().unwrap().push(change)
    });
    let change = Uuid::new_v4();
    let wedged = claims.try_claim(change).unwrap();
    let handed_off = Arc::new(AtomicBool::new(false));
    wedged.carried_by_session(handed_off.clone());
    assert!(claims.try_claim_for_lane(change).is_none());

    handed_off.store(true, Ordering::Release);
    let continuation = claims.try_claim(change).expect("the duty moved on");
    drop(wedged);
    assert!(told.lock().unwrap().is_empty());
    drop(continuation);
    assert_eq!(*told.lock().unwrap(), vec![change]);
}

#[test]
fn claims_are_per_change() {
    let claims = Arc::new(ApplyClaims::default());
    let _a = claims.try_claim(Uuid::new_v4()).unwrap();
    assert!(claims.try_claim(Uuid::new_v4()).is_some());
}

#[tokio::test]
async fn a_claim_never_outlives_its_holder() {
    let claims = Arc::new(ApplyClaims::default());
    let change = Uuid::new_v4();

    fn failing_apply(claims: &Arc<ApplyClaims>, change: Uuid) -> Result<(), &'static str> {
        let _claim = claims.try_claim(change).unwrap();
        Err("the apply failed")
    }
    let errored = failing_apply(&claims, change);
    assert!(errored.is_err());
    assert!(claims.try_claim(change).is_some(), "an error lets go");

    let panicked = tokio::spawn({
        let claims = claims.clone();
        async move {
            let _claim = claims.try_claim(change).unwrap();
            panic!("the apply panicked");
        }
    });
    assert!(panicked.await.is_err());
    assert!(claims.try_claim(change).is_some(), "a panic lets go");

    let (claimed_tx, claimed_rx) = tokio::sync::oneshot::channel();
    let parked = tokio::spawn({
        let claims = claims.clone();
        async move {
            let _claim = claims.try_claim(change).unwrap();
            claimed_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    claimed_rx.await.unwrap();
    assert!(
        claims.try_claim(change).is_none(),
        "the parked apply holds it"
    );
    parked.abort();
    assert!(parked.await.unwrap_err().is_cancelled());
    assert!(
        claims.try_claim(change).is_some(),
        "a dropped request future lets go"
    );
}
