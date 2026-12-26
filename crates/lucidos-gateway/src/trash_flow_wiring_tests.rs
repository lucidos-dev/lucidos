use crate::server::GatewayState;

#[tokio::test]
async fn empty_trash_confirms_under_the_flow_locks() {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let legacy = state.app_data().join("deleted/legacy-folder");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("data"), "keep").unwrap();
    let batch = state.freeze_empty_trash().await.unwrap();
    assert_eq!(batch.members.len(), 1);
    let refused = state
        .confirm_empty_trash(&batch.id, "wrong")
        .await
        .err()
        .unwrap();
    assert_eq!(refused.message(), "confirmation does not match");
    let result = state
        .confirm_empty_trash(&batch.id, &batch.phrase)
        .await
        .unwrap();
    assert_eq!(result.results[0].status, "purged");
    assert!(!legacy.exists());
}
