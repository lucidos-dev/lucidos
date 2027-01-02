use crate::server::*;
use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use lucidos_gateway_base::auth;
use lucidos_gateway_base::registry::Workspace;
use lucidos_gateway_storage::cleanup_actions::*;
use lucidos_gateway_storage::postgres;
use std::path::{Path, PathBuf};

pub(crate) fn peer_service(state: &GatewayState, data: &str) -> PathBuf {
    let unit = state
        .app_data()
        .join("install-home/Library/LaunchAgents/com.lucidos.gateway.peer.plist");
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(&unit, format!("<key>LUCIDOS_GATEWAY_DATA</key>\n{data}\n")).unwrap();
    unit
}

async fn finished_review(state: &GatewayState) -> lucidos_gateway_storage::cleanup::Review {
    state.storage().cleanup_review.lock().unwrap().invalidate();
    state.cleanup_review();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let review = state
                .storage()
                .cleanup_review
                .lock()
                .unwrap()
                .report
                .clone();
            if review.scanned_at.is_some() {
                return review;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

async fn confirm_folder(state: &GatewayState, batch_id: &str, directory: &Path) -> MemberResult {
    let bytes = lucidos_gateway_storage::cleanup::allocated_bytes(directory).unwrap();
    let members = vec![FrozenMember {
        id: lucidos_gateway_storage::cleanup::folder_id(directory),
        fingerprint: lucidos_gateway_storage::cleanup::folder_fingerprint(directory, false, bytes)
            .unwrap(),
        resource: FrozenResource::Folder {
            directory: directory.to_owned(),
        },
        retained_branches: vec![],
    }];
    let batch = Batch {
        id: batch_id.into(),
        phrase: batch_confirmation_phrase(&members).unwrap(),
        members,
        results: vec![],
        actor: None,
        audits: Default::default(),
    };
    let root = batch_root(state.app_data(), &batch.id).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    save(&batch, &root).unwrap();
    let mut done = state
        .confirm_cleanup_with_observation(&batch.id, &batch.phrase, "device", |_| {
            std::future::ready(Err("a folder has no database".into()))
        })
        .await
        .unwrap();
    done.results.remove(0)
}

#[tokio::test]
async fn a_fixture_cleanup_scan_reads_no_machine_cluster() {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let review = finished_review(&state).await;
    assert!(review.rows.iter().all(|row| row.database.is_none()));
    assert!(
        review
            .warnings
            .iter()
            .any(|warning| warning.starts_with("Database discovery unavailable")),
        "{:?}",
        review.warnings
    );
}

#[tokio::test]
async fn an_absent_peer_registry_keeps_its_workspaces_out_of_cleanup() {
    for mountpoint_exists in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let root = temp.path().canonicalize().unwrap().join("workspaces");
        let (own, theirs) = (root.join("own"), root.join("theirs"));
        for dir in [&own, &theirs] {
            std::fs::create_dir_all(dir.join(".lucidos")).unwrap();
            std::fs::create_dir_all(dir.join("data")).unwrap();
        }
        let mut workspace = Workspace::gateway_provisioned("own".into(), "Own".into(), 9100);
        workspace.dir = own.to_string_lossy().into_owned();
        state
            .registry_mutex()
            .lock()
            .unwrap()
            .workspaces
            .push(workspace);
        let peer = temp.path().join("unmounted");
        if mountpoint_exists {
            std::fs::create_dir(&peer).unwrap();
        }
        peer_service(&state, &format!("<string>{}</string>", peer.display()));

        let review = finished_review(&state).await;
        assert!(review.rows.iter().all(|row| row.workspace.is_some()));
        assert!(review.registered_databases.is_none());
        assert!(
            review
                .warnings
                .iter()
                .any(|warning| warning.contains(peer.to_str().unwrap())),
            "{:?}",
            review.warnings
        );
        let refused = confirm_folder(&state, "batch-absent", &theirs).await;
        assert_eq!(refused.status, "skipped");
        assert!(refused.detail.unwrap().contains(peer.to_str().unwrap()));
        assert!(theirs.join("data").is_dir());

        std::fs::create_dir_all(peer.join("config")).unwrap();
        std::fs::write(peer.join("config/workspaces.json"), r#"{"workspaces":[]}"#).unwrap();
        let review = finished_review(&state).await;
        assert!(review.rows.iter().any(|row| row.directory == theirs));
        let deleted = confirm_folder(&state, "batch-known", &theirs).await;
        assert_eq!(deleted.status, "deleted", "{:?}", deleted.detail);
        assert!(!theirs.exists());
    }
}

#[tokio::test]
async fn owner_retry_reuses_interrupted_journal_and_original_audit() {
    for observation in [Some(false), Some(true), None] {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("retained"), "unique work").unwrap();
        let mut workspace =
            Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
        workspace.dir = source.to_string_lossy().into_owned();
        workspace.cleanup.origin = lucidos_gateway_base::registry::WorkspaceOrigin::Eval;
        workspace.cleanup.ephemeral = true;
        let token = "owner-secret";
        workspace.cleanup.owner_token_digest = Some(lucidos_gateway_base::auth::digest(token));
        {
            let mut registry = state.registry_mutex().lock().unwrap();
            registry.workspaces.push(workspace.clone());
            registry.save(&state.storage().registry_path).unwrap();
        }
        state
            .workspace_order()
            .replace(
                crate::workspace_order::WorkspaceOrder::new(vec![
                    "scratch".into(),
                    "scratch@cloud".into(),
                ])
                .unwrap(),
            )
            .unwrap();
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            state.app_data(),
            "scratch",
            lucidos_gateway_base::cleanup_audit::Actor::Owner {
                workspace_id: "scratch".into(),
            },
        )
        .unwrap();
        let (mut entry, journal) = lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &workspace,
            source.clone(),
            |_| Ok(()),
        )
        .unwrap();
        entry.audit = Some(audit.clone());
        entry.save(&journal).unwrap();
        lucidos_gateway_storage::trash::rename_exclusive(&source, &journal.join("workspace"))
            .unwrap();
        let result = state
            .delete_workspace_authorized_with_observation(
                "scratch",
                crate::server::DeleteAuthority::OwnerToken {
                    confirm: Some("Scratch"),
                    owner_token: Some(token),
                },
                |database| {
                    assert_eq!(database, "lucidos_scratch");
                    std::future::ready(observation.ok_or_else(|| "catalog unavailable".into()))
                },
            )
            .await;
        assert_eq!(result.is_ok(), observation == Some(false));
        assert_eq!(
            audit.is_completed(state.app_data()).unwrap(),
            observation == Some(false)
        );
        assert_eq!(
            state.registry_mutex().lock().unwrap().contains("scratch"),
            observation != Some(false)
        );
        assert_eq!(
            state.workspace_order().keys(),
            if observation == Some(false) {
                vec!["scratch@cloud"]
            } else {
                vec!["scratch", "scratch@cloud"]
            }
        );
        assert!(!source.exists());
        assert_eq!(
            std::fs::read_to_string(journal.join("workspace/retained")).unwrap(),
            "unique work"
        );
        assert_eq!(
            std::fs::read_dir(state.app_data().join("deleted"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            std::fs::read_dir(state.app_data().join("cleanup-events"))
                .unwrap()
                .count(),
            if observation == Some(false) { 2 } else { 1 }
        );
    }
}

#[tokio::test]
async fn batch_retry_finishes_moved_folder_and_registered_journals() {
    for registered in [false, true] {
        for observation in [Some(false), Some(true), None] {
            let temp = tempfile::tempdir().unwrap();
            let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
            let source = temp.path().join("source");
            std::fs::create_dir(&source).unwrap();
            std::fs::write(source.join("retained"), "unique work").unwrap();
            let mut workspace =
                Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
            workspace.dir = source.to_string_lossy().into_owned();
            let resource = if registered {
                {
                    let mut registry = state.registry_mutex().lock().unwrap();
                    registry.workspaces.push(workspace.clone());
                    registry.save(&state.storage().registry_path).unwrap();
                }
                FrozenResource::registered(workspace.clone())
            } else {
                FrozenResource::Folder {
                    directory: source.clone(),
                }
            };
            let actor = lucidos_gateway_base::cleanup_audit::Actor::Device {
                device_id: "first-device".into(),
            };
            let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
                state.app_data(),
                "scratch",
                actor.clone(),
            )
            .unwrap();
            let (mut entry, journal) = if registered {
                lucidos_gateway_storage::trash::Entry::prepare(
                    &state.app_data().join("deleted"),
                    &workspace,
                    source.clone(),
                    |path| {
                        std::fs::write(path, "recovery dump")?;
                        Ok(())
                    },
                )
                .unwrap()
            } else {
                lucidos_gateway_storage::trash::Entry::prepare_folder(
                    &state.app_data().join("deleted"),
                    source.clone(),
                )
                .unwrap()
            };
            entry.audit = Some(audit.clone());
            entry.save(&journal).unwrap();
            lucidos_gateway_storage::trash::rename_exclusive(&source, &journal.join("workspace"))
                .unwrap();
            let root = batch_root(state.app_data(), "batch-test").unwrap();
            std::fs::create_dir_all(&root).unwrap();
            let phrase = if registered {
                "Delete Scratch".to_owned()
            } else {
                format!("Delete {}", source.display())
            };
            let batch = Batch {
                id: "batch-test".into(),
                phrase: phrase.clone(),
                members: vec![FrozenMember {
                    id: "scratch".into(),
                    fingerprint: "obsolete".into(),
                    resource,
                    retained_branches: vec![],
                }],
                results: vec![],
                actor: Some(actor),
                audits: [("scratch".into(), audit.clone())].into_iter().collect(),
            };
            save(&batch, &root).unwrap();
            let mut called = false;
            let result = state
                .confirm_cleanup_with_observation(
                    "batch-test",
                    &phrase,
                    "another-device",
                    |database| {
                        called = true;
                        assert_eq!(database, "lucidos_scratch");
                        std::future::ready(observation.ok_or_else(|| "catalog unavailable".into()))
                    },
                )
                .await;
            assert_eq!(called, registered);
            let stored: Batch =
                serde_json::from_reader(std::fs::File::open(root.join("batch.json")).unwrap())
                    .unwrap();
            if !registered || observation == Some(false) {
                assert_eq!(result.unwrap().results[0].status, "deleted");
                assert!(audit.is_completed(state.app_data()).unwrap());
                assert!(!state.registry_mutex().lock().unwrap().contains("scratch"));
            } else {
                assert!(result.is_err());
                assert!(stored.results.is_empty());
                assert!(state.registry_mutex().lock().unwrap().contains("scratch"));
                assert!(!audit.is_completed(state.app_data()).unwrap());
            }
            assert!(!source.exists());
            assert_eq!(
                std::fs::read_to_string(journal.join("workspace/retained")).unwrap(),
                "unique work"
            );
        }
    }
}

#[tokio::test]
async fn batch_retry_reconciles_drop_and_preserves_pending_on_unknown_or_present() {
    for observation in [None, Some(true), Some(false)] {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let root = batch_root(state.app_data(), "batch-test").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let actor = lucidos_gateway_base::cleanup_audit::Actor::Device {
            device_id: "device".into(),
        };
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            state.app_data(),
            "database:lucidos_scratch",
            actor.clone(),
        )
        .unwrap();
        let (mut entry, journal) = lucidos_gateway_storage::trash::DatabaseEntry::prepare(
            &state.app_data().join("deleted"),
            "lucidos_scratch",
        )
        .unwrap();
        entry.audit = Some(audit.clone());
        std::fs::write(journal.join("database.dump"), b"dump").unwrap();
        entry.commit_dump(&journal).unwrap();
        entry.phase = lucidos_gateway_storage::trash::Phase::Moved;
        entry.drop_started = Some(true);
        entry.save(&journal).unwrap();
        let batch = Batch {
            id: "batch-test".into(),
            phrase: "Delete lucidos_scratch".into(),
            members: vec![FrozenMember {
                id: "database:lucidos_scratch".into(),
                fingerprint: "obsolete".into(),
                resource: FrozenResource::Database {
                    database: "lucidos_scratch".into(),
                },
                retained_branches: vec![],
            }],
            results: vec![],
            actor: Some(actor),
            audits: [("database:lucidos_scratch".into(), audit.clone())]
                .into_iter()
                .collect(),
        };
        save(&batch, &root).unwrap();
        let mut called = false;
        let result = state
            .confirm_cleanup_with_observation(
                "batch-test",
                "Delete lucidos_scratch",
                "another-device",
                |database| {
                    called = true;
                    assert_eq!(database, "lucidos_scratch");
                    std::future::ready(observation.ok_or_else(|| "catalog unavailable".into()))
                },
            )
            .await;
        assert!(called, "catalog observer was not reached");
        let stored: Batch =
            serde_json::from_reader(std::fs::File::open(root.join("batch.json")).unwrap()).unwrap();
        if observation == Some(false) {
            assert_eq!(result.unwrap().results[0].status, "deleted");
            assert_eq!(stored.results[0].status, "deleted");
            assert!(audit.is_completed(state.app_data()).unwrap());
        } else {
            assert!(result.is_err());
            assert!(stored.results.is_empty());
            assert!(!audit.is_completed(state.app_data()).unwrap());
        }
        assert_eq!(stored.audits["database:lucidos_scratch"], audit);
    }
}

#[tokio::test]
async fn resource_publication_lock_serializes_gateways_before_registration() {
    let temp = tempfile::tempdir().unwrap();
    let shared = temp.path().join("shared-home");
    let mut first = GatewayState::for_tests_with_static_dir(Some(temp.path().join("first")));
    let mut second = GatewayState::for_tests_with_static_dir(Some(temp.path().join("second")));
    first.storage_mut().snapshot_home = shared.clone();
    second.storage_mut().snapshot_home = shared;
    let held = first.resource_publication_lock().unwrap();
    assert!(second.resource_publication_lock().is_err());
    let result = second.create_workspace("Claim during cleanup").await;
    assert!(result.is_err());
    assert!(second
        .registry_mutex()
        .lock()
        .unwrap()
        .workspaces
        .is_empty());
    let dir = temp.path().join("orphan");
    std::fs::create_dir(&dir).unwrap();
    let result = second
        .adopt_workspace_with_cleanup(&dir, None, None, None, &Default::default(), false)
        .await;
    assert!(result.is_err());
    assert!(second
        .registry_mutex()
        .lock()
        .unwrap()
        .workspaces
        .is_empty());
    assert!(!dir.join(".lucidos").exists());
    let inherited_descriptor = held.inherited_descriptor();
    drop(held);
    let held = second.resource_publication_lock().unwrap();
    drop(inherited_descriptor);
    assert!(first.resource_publication_lock().is_err());
    drop(held);
    second
        .adopt_workspace_with_cleanup(&dir, None, None, None, &Default::default(), false)
        .await
        .unwrap();
    assert_eq!(second.registry_mutex().lock().unwrap().workspaces.len(), 1);
}

#[tokio::test]
async fn gated_workspace_delete_freezes_without_review_and_skips_a_changed_member() {
    let (Some(bin), Some(lib)) = (
        std::env::var_os("LUCIDOS_PG_BIN_DIR").map(PathBuf::from),
        std::env::var_os("LUCIDOS_PG_LIB_DIR").map(PathBuf::from),
    ) else {
        lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
            "SKIP workspace delete integration test: no bundled Postgres"
        ));
        return;
    };
    if !crate::private_child::in_private_child(
        module_path!(),
        "gated_workspace_delete_freezes_without_review_and_skips_a_changed_member",
    ) {
        return;
    }
    struct TestCluster {
        bin: PathBuf,
        lib: PathBuf,
        data: PathBuf,
    }
    impl Drop for TestCluster {
        fn drop(&mut self) {
            postgres::stop_cluster_robustly(&self.bin, &self.lib, &self.data);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let mut state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let _cluster = TestCluster {
        bin: bin.clone(),
        lib: lib.clone(),
        data: postgres::embedded_data_dir(state.app_data()),
    };
    let backend = postgres::PgBackend::Embedded {
        bin: bin.clone(),
        lib,
    };
    state.storage_mut().pg_backend = backend.clone();
    for (id, name, port) in [
        ("keep", "Keep this workspace", 9100),
        ("delete", "Delete this workspace", 9101),
        ("unselected", "Unselected workspace", 9102),
    ] {
        let mut workspace = Workspace::gateway_provisioned(id.into(), name.into(), port);
        if id == "keep" {
            workspace.cleanup.origin = lucidos_gateway_base::registry::WorkspaceOrigin::Agent;
        }
        std::fs::create_dir_all(workspace.resolve_dir(state.app_data())).unwrap();
        state
            .registry_mutex()
            .lock()
            .unwrap()
            .workspaces
            .push(workspace);
        if id == "unselected" {
            continue;
        }
        postgres::ensure(
            &backend,
            id,
            state.app_data(),
            state.app_data(),
            postgres::DatabaseStartup::Restore,
        )
        .await
        .unwrap();
        postgres::cleanup_query_database(
            &backend,
            state.app_data(),
            &postgres::database_name(id).unwrap(),
            "CREATE TABLE events (created timestamptz)",
        )
        .unwrap();
    }
    assert!(state
        .storage()
        .cleanup_review
        .lock()
        .unwrap()
        .report
        .scanned_at
        .is_none());

    let batch = state
        .freeze_workspace_deletion(vec!["keep".into(), "delete".into()])
        .await
        .unwrap();
    assert_eq!(
        batch
            .members
            .iter()
            .map(|member| member.id.as_str())
            .collect::<Vec<_>>(),
        ["keep", "delete"]
    );
    assert_eq!(
        batch.phrase,
        "Delete 2 workspaces: Keep this workspace, Delete this workspace"
    );
    assert!(!batch.members[0].database_backup);
    assert!(batch.members[1].database_backup);
    let keep = state
        .registry_mutex()
        .lock()
        .unwrap()
        .get("keep")
        .unwrap()
        .resolve_dir(state.app_data());
    std::fs::write(keep.join("new-work"), "preserve this").unwrap();

    let complete = state
        .confirm_cleanup(&batch.id, &batch.phrase, "device")
        .await
        .unwrap();
    assert_eq!(complete.results[0].status, "skipped");
    assert_eq!(
        complete.results[1].status, "deleted",
        "{:?}",
        complete.results[1].detail
    );
    assert!(keep.join("new-work").exists());
    let registry = state.registry_mutex().lock().unwrap();
    assert!(registry.get("keep").is_some());
    assert!(registry.get("delete").is_none());
    assert!(registry.get("unselected").is_some());
}

#[tokio::test]
async fn recovered_member_finishes_as_skipped_without_database_effects() {
    for database in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let actor = lucidos_gateway_base::cleanup_audit::Actor::Device {
            device_id: "device".into(),
        };
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (id, resource) = if database {
            (
                "database:lucidos_sample",
                FrozenResource::Database {
                    database: "lucidos_sample".into(),
                },
            )
        } else {
            (
                "folder",
                FrozenResource::Folder {
                    directory: source.clone(),
                },
            )
        };
        let audit =
            lucidos_gateway_base::cleanup_audit::Audit::begin(state.app_data(), id, actor.clone())
                .unwrap();
        let parent = state.app_data().join("deleted");
        if database {
            let (mut entry, root) =
                lucidos_gateway_storage::trash::DatabaseEntry::prepare(&parent, "lucidos_sample")
                    .unwrap();
            entry.audit = Some(audit.clone());
            entry.phase = lucidos_gateway_storage::trash::Phase::Restored;
            entry.save(&root).unwrap();
        } else {
            let (mut entry, root) =
                lucidos_gateway_storage::trash::Entry::prepare_folder(&parent, source).unwrap();
            entry.audit = Some(audit.clone());
            entry.phase = lucidos_gateway_storage::trash::Phase::Restored;
            entry.save(&root).unwrap();
        }
        let members = vec![FrozenMember {
            id: id.into(),
            fingerprint: "old".into(),
            resource,
            retained_branches: vec![],
        }];
        let batch = Batch {
            id: "batch-test".into(),
            phrase: batch_confirmation_phrase(&members).unwrap(),
            members,
            results: vec![],
            actor: Some(actor),
            audits: [(id.into(), audit)].into_iter().collect(),
        };
        let root = batch_root(state.app_data(), &batch.id).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        save(&batch, &root).unwrap();
        let result = state
            .confirm_cleanup_with_observation(&batch.id, &batch.phrase, "device", |_| {
                std::future::ready(Err(
                    "recovered deletion must not observe the database".into()
                ))
            })
            .await
            .unwrap();
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].status, "skipped");
    }
}

#[tokio::test]
async fn generic_protected_confirmation_refuses_before_authorization_or_observation() {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let root = batch_root(state.app_data(), "batch-test").unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let batch = Batch {
        id: "batch-test".into(),
        phrase: "Delete 1 workspaces".into(),
        members: vec![FrozenMember {
            id: "sample".into(),
            fingerprint: "observed".into(),
            resource: FrozenResource::registered(Workspace::gateway_provisioned(
                "sample".into(),
                "Protected".into(),
                9100,
            )),
            retained_branches: vec![],
        }],
        results: vec![],
        actor: None,
        audits: Default::default(),
    };
    save(&batch, &root).unwrap();
    let before = std::fs::read(root.join("batch.json")).unwrap();
    let mut observed = false;
    let error = state
        .confirm_cleanup_with_observation("batch-test", &batch.phrase, "device", |_| {
            observed = true;
            std::future::ready(Ok(false))
        })
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.into_response().status(),
        axum::http::StatusCode::BAD_REQUEST
    );
    assert!(!observed);
    assert_eq!(std::fs::read(root.join("batch.json")).unwrap(), before);
    assert!(!state.app_data().join("cleanup-events").exists());
    assert!(!state.app_data().join("deleted").exists());
}

#[tokio::test]
async fn retry_recovers_completion_after_trash_and_batch_result_were_lost() {
    for completion_source in ["purged", "terminal-journal", "corrupt-event"] {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let root = batch_root(state.app_data(), "batch-test").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let actor = lucidos_gateway_base::cleanup_audit::Actor::Device {
            device_id: "first-device".into(),
        };
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            state.app_data(),
            "scratch",
            actor.clone(),
        )
        .unwrap();
        let batch = Batch {
            id: "batch-test".into(),
            phrase: "Delete Scratch".into(),
            members: vec![FrozenMember {
                id: "scratch".into(),
                fingerprint: "old".into(),
                resource: FrozenResource::registered(Workspace::gateway_provisioned(
                    "scratch".into(),
                    "Scratch".into(),
                    9100,
                )),
                retained_branches: vec![],
            }],
            results: vec![],
            actor: Some(actor),
            audits: [("scratch".into(), audit.clone())].into_iter().collect(),
        };
        save(&batch, &root).unwrap();
        if completion_source == "terminal-journal" {
            let source = temp.path().join("source");
            std::fs::create_dir(&source).unwrap();
            let FrozenResource::Registered { workspace } = &batch.members[0].resource else {
                panic!("registered fixture")
            };
            let (mut entry, journal_root) = lucidos_gateway_storage::trash::Entry::prepare(
                &state.app_data().join("deleted"),
                workspace,
                source,
                |_| Ok(()),
            )
            .unwrap();
            entry.audit = Some(audit.clone());
            entry.move_folder(&journal_root).unwrap();
            entry.phase = lucidos_gateway_storage::trash::Phase::Completed;
            std::fs::write(
                journal_root.join("entry.json"),
                serde_json::to_vec(&entry).unwrap(),
            )
            .unwrap();
            assert!(!audit.is_completed(state.app_data()).unwrap());
        } else {
            audit.completed(state.app_data()).unwrap();
        }
        if completion_source == "corrupt-event" {
            for event in std::fs::read_dir(state.app_data().join("cleanup-events")).unwrap() {
                let path = event.unwrap().path();
                if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains("WorkspaceDeleted")
                {
                    std::fs::write(path, b"{}").unwrap();
                }
            }
            assert!(state
                .confirm_cleanup("batch-test", "Delete Scratch", "second-device")
                .await
                .is_err());
            let stored: Batch =
                serde_json::from_reader(std::fs::File::open(root.join("batch.json")).unwrap())
                    .unwrap();
            assert!(stored.results.is_empty());
            assert_eq!(stored.audits["scratch"], audit);
            continue;
        }
        let result = state
            .confirm_cleanup("batch-test", "Delete Scratch", "second-device")
            .await
            .unwrap();
        assert_eq!(result.results[0].status, "deleted");
        assert_eq!(result.audits["scratch"], audit);
        let stored: Batch =
            serde_json::from_reader(std::fs::File::open(root.join("batch.json")).unwrap()).unwrap();
        assert_eq!(stored.results[0].status, "deleted");
        assert_eq!(stored.audits["scratch"], audit);
        assert!(serde_json::to_value(result.public())
            .unwrap()
            .get("audits")
            .is_none());
        assert_eq!(
            std::fs::read_dir(state.app_data().join("cleanup-events"))
                .unwrap()
                .count(),
            2
        );
    }
}

#[tokio::test]
async fn changed_member_is_skipped_without_database_access_and_result_is_durable() {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let mut ws = Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
    let root = batch_root(state.app_data(), "batch-test").unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let batch = Batch {
        id: "batch-test".into(),
        phrase: "Delete Scratch".into(),
        members: vec![FrozenMember {
            id: ws.id.clone(),
            fingerprint: "old".into(),
            resource: FrozenResource::registered(ws.clone()),
            retained_branches: vec![],
        }],
        results: vec![],
        actor: None,
        audits: Default::default(),
    };
    save(&batch, &root).unwrap();
    ws.name = "Renamed".into();
    state.registry_mutex().lock().unwrap().workspaces.push(ws);
    let result = state
        .confirm_cleanup("batch-test", "Delete Scratch", "test-device")
        .await
        .unwrap();
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].status, "skipped");
    let saved: Batch =
        serde_json::from_reader(std::fs::File::open(root.join("batch.json")).unwrap()).unwrap();
    assert_eq!(saved.results[0].status, "skipped");
    assert_eq!(
        saved.actor,
        Some(lucidos_gateway_base::cleanup_audit::Actor::Device {
            device_id: "test-device".into(),
        })
    );
    let repeated = state
        .confirm_cleanup("batch-test", "Delete Scratch", "another-device")
        .await
        .unwrap();
    assert_eq!(repeated.actor, saved.actor);
    assert_eq!(repeated.results.len(), 1);
    let events: Vec<_> = std::fs::read_dir(state.app_data().join("cleanup-events"))
        .unwrap()
        .map(|entry| {
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(entry.unwrap().path()).unwrap(),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event_type"], "WorkspaceDeletionAuthorized");
    assert_eq!(events[0]["actor"]["device_id"], "test-device");
    assert_eq!(state.registry_mutex().lock().unwrap().workspaces.len(), 1);
}
#[tokio::test]
async fn an_unrelated_damaged_trash_entry_never_blocks_a_confirmed_batch() {
    use lucidos_gateway_base::cleanup_audit::{Actor, Audit};
    use lucidos_gateway_storage::trash::{Entry, Phase};
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let actor = Actor::Device {
        device_id: "device".into(),
    };
    let source = temp.path().join("unrelated");
    std::fs::create_dir(&source).unwrap();
    let audit = Audit::begin(state.app_data(), "unrelated", actor).unwrap();
    let (mut entry, journal) =
        Entry::prepare_folder(&state.app_data().join("deleted"), source).unwrap();
    entry.audit = Some(audit);
    entry.move_folder(&journal).unwrap();
    entry.phase = Phase::Completed;
    entry.save(&journal).unwrap();
    for event in std::fs::read_dir(state.app_data().join("cleanup-events")).unwrap() {
        let path = event.unwrap().path();
        if path.to_str().unwrap().ends_with("-WorkspaceDeleted.json") {
            std::fs::write(path, b"{}").unwrap();
        }
    }
    let root = batch_root(state.app_data(), "batch-test").unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let batch = Batch {
        id: "batch-test".into(),
        phrase: "Delete Scratch".into(),
        members: vec![FrozenMember {
            id: "scratch".into(),
            fingerprint: "old".into(),
            resource: FrozenResource::registered(Workspace::gateway_provisioned(
                "scratch".into(),
                "Scratch".into(),
                9100,
            )),
            retained_branches: vec![],
        }],
        results: vec![],
        actor: None,
        audits: Default::default(),
    };
    save(&batch, &root).unwrap();
    let result = state
        .confirm_cleanup("batch-test", "Delete Scratch", "device")
        .await
        .unwrap();
    assert_eq!(
        result.results[0].detail.as_deref(),
        Some("workspace is no longer registered")
    );
}

#[tokio::test]
async fn batch_routes_reject_local_and_agent_credentials_without_writes() {
    use tower::ServiceExt as _;
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    for uri in [
        "/cleanup/batches",
        "/cleanup/batches/batch-test/confirm",
        "/trash/workspace-test/restore",
        "/trash/empty-batches",
        "/trash/empty-batches/empty-test/confirm",
    ] {
        for agent in [false, true] {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"members":[],"confirm":"Delete 0 workspaces"}"#,
                ))
                .unwrap();
            if agent {
                request.extensions_mut().insert(auth::AuthenticatedDevice {
                    id: "test".into(),
                    label: "Test device".into(),
                });
                request.headers_mut().insert(
                    lucidos_gateway_base::auth::HEADER_AGENT_ORIGIN_TOKEN,
                    HeaderValue::from_static("subprocess"),
                );
            }
            let response = crate::control::router()
                .with_state(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(!state.app_data().join("cleanup-batches").exists());
            assert!(!state.app_data().join("deleted").exists());
        }
    }
}

#[tokio::test]
async fn paired_device_cannot_bypass_frozen_cleanup_with_direct_delete() {
    use tower::ServiceExt as _;
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let mut request = axum::http::Request::builder()
        .method("DELETE")
        .uri("/workspaces/sample")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"confirm":"Sample"}"#))
        .unwrap();
    request.extensions_mut().insert(auth::AuthenticatedDevice {
        id: "test".into(),
        label: "Test device".into(),
    });
    let response = crate::control::router()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("frozen cleanup batch"));
    assert!(!state.app_data().join("deleted").exists());
}
