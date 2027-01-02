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

#[tokio::test]
async fn an_install_stuck_on_a_half_emptied_entry_heals_and_empties_it() {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let deleted = state.app_data().join("deleted");
    let source = state.app_data().join("folder");
    std::fs::create_dir_all(&source).unwrap();
    let (mut entry, root) =
        lucidos_gateway_storage::trash::Entry::prepare_folder(&deleted, source).unwrap();
    entry.move_folder(&root).unwrap();
    entry.phase = lucidos_gateway_storage::trash::Phase::Completed;
    entry.save(&root).unwrap();
    state.freeze_empty_trash().await.unwrap();
    std::fs::remove_file(root.join("entry.json")).unwrap();

    assert!(!state.recovery_blocks_workspace("scratch"));
    let batch = state.freeze_empty_trash().await.unwrap();
    let result = state
        .confirm_empty_trash(&batch.id, &batch.phrase)
        .await
        .unwrap();
    assert_eq!(result.results[0].status, "purged");
    assert!(!root.exists());
}
