use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lucidos_core::engine::apply_claim::{ApplyClaimKind, ApplyClaims};
use uuid::Uuid;

#[test]
fn applying_change_ids_lists_only_live_apply_claims() {
    let claims = Arc::new(ApplyClaims::default());
    let applying = Uuid::new_v4();
    let discarding = Uuid::new_v4();
    let setting_aside = Uuid::new_v4();
    let handed_off = Uuid::new_v4();

    let apply_guard = claims.try_claim(applying).expect("apply claim");
    let _discard_guard = claims
        .try_claim_as(discarding, ApplyClaimKind::Discard)
        .expect("discard claim");
    let _set_aside_guard = claims
        .try_claim_as(setting_aside, ApplyClaimKind::SetAside)
        .expect("set aside claim");
    let handed_guard = claims.try_claim(handed_off).expect("handed off claim");
    let flag = Arc::new(AtomicBool::new(false));
    handed_guard.carried_by_session(flag.clone());

    let mut active = claims.applying_change_ids();
    active.sort();
    let mut expected = vec![applying, handed_off];
    expected.sort();
    assert_eq!(active, expected);

    flag.store(true, Ordering::Release);
    assert_eq!(claims.applying_change_ids(), vec![applying]);

    drop(apply_guard);
    assert!(claims.applying_change_ids().is_empty());
}
