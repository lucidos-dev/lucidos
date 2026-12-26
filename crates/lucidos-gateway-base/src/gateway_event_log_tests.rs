use super::*;

fn device(id: &str, credential: &str, last_seen_at: Option<&str>) -> PairedDevice {
    PairedDevice {
        id: id.into(),
        label: format!("Device {id}"),
        credential_digest: auth::digest(credential),
        paired_at: "2026-08-17T00:00:00Z".into(),
        last_seen_at: last_seen_at.map(str::to_string),
    }
}

fn record(
    log: &EventLog,
    directory: &mut Directory,
    decide: impl FnOnce(&Directory) -> Vec<GatewayEvent>,
) {
    let events = decide(directory);
    let logged: Vec<LoggedEvent> = events.into_iter().map(LoggedEvent::now).collect();
    log.append(&logged).unwrap();
    for event in &logged {
        directory.apply(event);
    }
}

fn reopen(dir: &Path) -> Directory {
    open(dir, None).unwrap().1
}

#[test]
fn replaying_the_log_gives_the_live_state() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Fresh);

    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    let owner = live.first_user().unwrap().id.clone();
    record(&log, &mut live, |d| d.add_user("Sam").unwrap());
    let sam = live.users[1].id.clone();
    record(&log, &mut live, |d| {
        d.pair("d2", "Laptop", "digest-2", Some(&sam)).unwrap()
    });
    record(&log, &mut live, |d| {
        d.add_email(&sam, " Sam@Example.com ").unwrap()
    });
    record(&log, &mut live, |d| d.move_device("d1", &sam).unwrap());
    record(&log, &mut live, |_| {
        vec![GatewayEvent::DeviceSeen {
            device_id: "d2".into(),
        }]
    });
    record(&log, &mut live, |d| d.rename_user(&owner, "Alex").unwrap());
    record(&log, &mut live, |d| d.revoke("d2"));

    assert_eq!(reopen(dir.path()), live);
    assert_eq!(live.user_of_device("d1"), Some(sam.as_str()));
    assert_eq!(live.user_of_email("SAM@example.com").unwrap().id, sam);
    assert!(live.devices.devices.iter().all(|d| d.id != "d2"));
}

#[test]
fn a_first_pairing_creates_the_first_user_and_later_ones_join_it() {
    let directory = Directory::default();
    let events = directory.pair("d1", "Phone", "x", None).unwrap();
    assert!(matches!(&events[0], GatewayEvent::UserAdded { name, .. } if name == FIRST_USER_NAME));
    let mut directory =
        Directory::replay(&events.into_iter().map(LoggedEvent::now).collect::<Vec<_>>());
    let owner = directory.first_user().unwrap().id.clone();
    let second = directory.pair("d2", "Laptop", "y", None).unwrap();
    assert_eq!(second.len(), 1, "no second user is created");
    for event in second {
        directory.apply(&LoggedEvent::now(event));
    }
    assert_eq!(directory.devices_of(&owner), vec!["d1", "d2"]);
}

#[test]
fn a_pairing_for_a_removed_user_is_refused() {
    let directory = Directory::default();
    assert!(directory.pair("d1", "Phone", "x", Some("gone")).is_err());
}

#[test]
fn removing_a_user_revokes_its_devices_first() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    record(&log, &mut live, |d| d.add_user("Sam").unwrap());
    let sam = live.users[1].id.clone();
    record(&log, &mut live, |d| {
        d.pair("d2", "Laptop", "digest-2", Some(&sam)).unwrap()
    });

    let events = live.remove_user(&sam).unwrap();
    assert_eq!(
        events,
        vec![
            GatewayEvent::DeviceRevoked {
                device_id: "d2".into()
            },
            GatewayEvent::UserRemoved {
                user_id: sam.clone()
            },
        ]
    );
    record(&log, &mut live, |_| events);
    assert!(live.user(&sam).is_none());
    assert_eq!(live.devices.devices.len(), 1);
    assert_eq!(reopen(dir.path()), live);
}

#[test]
fn an_email_belongs_to_one_user() {
    let mut directory = Directory::default();
    for name in ["Sam", "Alex"] {
        for event in directory.add_user(name).unwrap() {
            directory.apply(&LoggedEvent::now(event));
        }
    }
    let (sam, alex) = (directory.users[0].id.clone(), directory.users[1].id.clone());
    for event in directory.add_email(&sam, "sam@example.com").unwrap() {
        directory.apply(&LoggedEvent::now(event));
    }
    assert!(directory.add_email(&alex, "SAM@example.com").is_err());
    assert!(directory
        .add_email(&sam, "sam@example.com")
        .unwrap()
        .is_empty());
    assert!(directory.add_email(&sam, "not an email").is_err());
    assert!(directory.add_email(&sam, "sam@localhost").is_err());
}

#[test]
fn the_device_store_migrates_once_into_one_user() {
    let dir = tempfile::tempdir().unwrap();
    let store = PairedDevices {
        devices: vec![
            device("d1", "cred-1", Some("2026-09-01T00:00:00Z")),
            device("d2", "cred-2", None),
        ],
    };
    store.save(&auth::paired_devices_path(dir.path())).unwrap();

    let (_, directory, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Migrated(2));
    assert_eq!(
        directory.devices, store,
        "every device and its last-seen survive"
    );
    assert_eq!(directory.users.len(), 1);
    let owner = &directory.users[0].id;
    assert_eq!(directory.devices_of(owner), vec!["d1", "d2"]);

    assert!(!auth::paired_devices_path(dir.path()).exists());
    let (_, again, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Replayed);
    assert_eq!(again, directory);
}

#[test]
fn the_legacy_store_seeds_and_is_never_written() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("legacy.json");
    PairedDevices {
        devices: vec![device("d1", "cred-1", None)],
    }
    .save(&legacy)
    .unwrap();
    let before = std::fs::read_to_string(&legacy).unwrap();
    let gateway = dir.path().join("gw");

    let (_, directory, opened) = open(&gateway, Some(&legacy)).unwrap();
    assert_eq!(opened, Opened::Migrated(1));
    assert_eq!(directory.devices.devices.len(), 1);
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), before);
}

#[test]
fn a_fresh_install_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (log, directory, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Fresh);
    assert_eq!(directory, Directory::default());
    assert!(!log.path().exists());
}

#[test]
fn a_torn_last_line_is_cut_off_and_the_rest_replays() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    let mut file = open_owner_only(log.path(), false).unwrap();
    file.write_all(br#"{"at":"2026-09-01T00:00:00Z","event":{"type":"DeviceRev"#)
        .unwrap();

    let (log, directory, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::RepairedTornTail);
    assert_eq!(directory, live);
    record(&log, &mut live, |d| d.revoke("d1"));
    assert_eq!(reopen(dir.path()), live);
}

#[test]
fn replay_terminates_a_complete_tail_before_the_next_append() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    let raw = std::fs::read_to_string(log.path()).unwrap();
    std::fs::write(log.path(), raw.strip_suffix('\n').unwrap()).unwrap();

    let (log, replayed, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Replayed);
    assert_eq!(replayed, live);
    record(&log, &mut live, |d| d.revoke("d1"));
    assert_eq!(reopen(dir.path()), live);
}

#[test]
fn a_failed_append_leaves_no_partial_line_behind() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    let mut file = open_owner_only(log.path(), false).unwrap();
    let failed = append_or_cut(&mut file, |file| {
        file.write_all(br#"{"at":"2026-09-01T00:00:00Z","event":{"type":"DeviceRev"#)?;
        Err(std::io::Error::other("no space left on device"))
    });
    assert!(failed.is_err());

    record(&log, &mut live, |d| d.revoke("d1"));
    let (_, directory, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::Replayed);
    assert_eq!(directory, live);
}

#[test]
fn a_bad_line_in_the_middle_is_an_error_rather_than_a_forgotten_revoke() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(LOG_FILE),
        "{ not json\n{\"at\":\"x\",\"event\":{\"type\":\"DeviceSeen\",\"data\":{\"device_id\":\"d1\"}}}\n",
    )
    .unwrap();
    assert!(open(dir.path(), None).is_err());
}

#[test]
fn an_invalid_last_line_with_a_newline_is_not_a_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "digest-1", None).unwrap()
    });
    let mut raw = std::fs::read_to_string(log.path()).unwrap();
    raw.push_str("{ not json\n");
    std::fs::write(log.path(), &raw).unwrap();

    assert!(open(dir.path(), None).is_err());
    assert_eq!(std::fs::read_to_string(log.path()).unwrap(), raw);
}

#[test]
fn the_log_never_holds_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", &auth::digest("cred-secret"), None)
            .unwrap()
    });
    let raw = std::fs::read_to_string(log.path()).unwrap();
    assert!(!raw.contains("cred-secret"));
}

#[cfg(unix)]
#[test]
fn the_log_is_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", "x", None).unwrap()
    });
    let mode = std::fs::metadata(log.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn a_relayed_user_is_recorded_only_when_it_changes() {
    let mut directory = Directory::default();
    let seen = RelayedDevice {
        device_id: "pair-1:d1".into(),
        user_id: "pair-1:op".into(),
        name: "Sam".into(),
        via: "laptop".into(),
        emails: vec!["sam@example.com".into()],
        label: "Phone".into(),
    };
    let event = directory.relayed_seen(seen.clone()).unwrap();
    directory.apply(&LoggedEvent::now(event));
    assert!(directory.relayed_seen(seen.clone()).is_none());
    let renamed = RelayedDevice {
        name: "Sam K".into(),
        ..seen.clone()
    };
    assert!(directory.relayed_seen(renamed).is_some());
    let new_email = RelayedDevice {
        emails: vec!["sam@example.org".into()],
        ..seen
    };
    assert!(directory.relayed_seen(new_email).is_some());
}

#[test]
fn an_ended_pairing_takes_only_its_own_relayed_users() {
    let mut directory = Directory::default();
    for (device, via) in [("pair-1:d1", "laptop"), ("pair-2:d1", "server")] {
        let seen = RelayedDevice {
            device_id: device.into(),
            user_id: format!("{via}:op"),
            name: "Sam".into(),
            via: via.into(),
            emails: vec![],
            label: "Phone".into(),
        };
        let event = directory.relayed_seen(seen).unwrap();
        directory.apply(&LoggedEvent::now(event));
    }
    let unseen = directory.pairing_forgotten("pair-3").unwrap();
    directory.apply(&LoggedEvent::now(unseen));
    assert!(directory.pairing_forgotten("pair-3").is_none());
    let forgotten = directory.pairing_forgotten("pair-1").unwrap();
    directory.apply(&LoggedEvent::now(forgotten));
    let left: Vec<&str> = directory
        .relayed
        .iter()
        .map(|r| r.device_id.as_str())
        .collect();
    assert_eq!(left, vec!["pair-2:d1"]);
    assert!(directory.tombstones.iter().any(|t| t.covers("pair-1:d2")));
    assert!(!directory.tombstones.iter().any(|t| t.covers("pair-10:d2")));
}

#[test]
fn revoked_access_survives_replay_without_a_name_or_pairing() {
    let directory = Directory::replay(&[
        LoggedEvent::now(GatewayEvent::DeviceRevoked {
            device_id: "phone".into(),
        }),
        LoggedEvent::now(GatewayEvent::RelayedDeviceRevoked {
            device_id: "p:phone".into(),
        }),
    ]);
    assert!(directory.device_identities().is_empty());
    for id in ["phone", "p:phone"] {
        assert!(directory.tombstones.iter().any(|t| t.covers(id)));
    }
    assert!(!directory.tombstones.iter().any(|t| t.covers("q:phone")));
}

#[test]
fn stale_threshold_includes_two_stamp_intervals() {
    let now = chrono::Utc::now();
    let boundary = now - chrono::Duration::days(30) - auth::LAST_SEEN_INTERVAL * 2;
    assert!(!auth::is_stale(&boundary.to_rfc3339(), now));
    assert!(auth::is_stale(
        &(boundary - chrono::Duration::seconds(1)).to_rfc3339(),
        now
    ));
    assert!(!auth::is_stale("invalid", now));
}

const PRE_RENAME_LOG: &str = r#"
{"at":"2026-08-17T00:00:00Z","event":{"type":"OperatorAdded","data":{"operator_id":"o1","name":"Owner"}}}
{"at":"2026-08-17T00:00:01Z","event":{"type":"DevicePaired","data":{"device_id":"d1","label":"Phone","credential_digest":"x","operator_id":"o1"}}}
{"at":"2026-08-17T00:00:02Z","event":{"type":"OperatorAdded","data":{"operator_id":"o2","name":"Sam"}}}
{"at":"2026-08-17T00:00:03Z","event":{"type":"OperatorEmailAdded","data":{"operator_id":"o2","email":"sam@example.com"}}}
{"at":"2026-08-17T00:00:04Z","event":{"type":"DeviceMoved","data":{"device_id":"d1","operator_id":"o2"}}}
{"at":"2026-08-17T00:00:05Z","event":{"type":"OperatorRenamed","data":{"operator_id":"o2","name":"Samantha"}}}
{"at":"2026-08-17T00:00:06Z","event":{"type":"DeviceSeen","data":{"device_id":"d1"}}}
{"at":"2026-08-17T00:00:07Z","event":{"type":"RelayedOperatorSeen","data":{"device_id":"p:d9","operator_id":"p:o9","name":"Kim","via":"A"}}}
{"at":"2026-08-17T00:00:08Z","event":{"type":"OperatorAdded","data":{"operator_id":"o3","name":"Gone"}}}
{"at":"2026-08-17T00:00:09Z","event":{"type":"OperatorRemoved","data":{"operator_id":"o3"}}}
"#;

#[test]
fn a_pre_rename_log_is_rewritten_once_and_replays_to_the_same_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE);
    std::fs::write(&path, PRE_RENAME_LOG).unwrap();

    let directory = reopen(dir.path());
    let expected = Directory::replay(&[
        LoggedEvent {
            at: "2026-08-17T00:00:00Z".into(),
            event: GatewayEvent::UserAdded {
                user_id: "o1".into(),
                name: "Owner".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:01Z".into(),
            event: GatewayEvent::DevicePaired {
                device_id: "d1".into(),
                label: "Phone".into(),
                credential_digest: "x".into(),
                user_id: "o1".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:02Z".into(),
            event: GatewayEvent::UserAdded {
                user_id: "o2".into(),
                name: "Sam".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:03Z".into(),
            event: GatewayEvent::UserEmailAdded {
                user_id: "o2".into(),
                email: "sam@example.com".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:04Z".into(),
            event: GatewayEvent::DeviceMoved {
                device_id: "d1".into(),
                user_id: "o2".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:05Z".into(),
            event: GatewayEvent::UserRenamed {
                user_id: "o2".into(),
                name: "Samantha".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:06Z".into(),
            event: GatewayEvent::DeviceSeen {
                device_id: "d1".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:07Z".into(),
            event: GatewayEvent::RelayedUserSeen {
                device_id: "p:d9".into(),
                user_id: "p:o9".into(),
                name: "Kim".into(),
                via: "A".into(),
                facts: RelayFacts::default(),
                emails: Vec::new(),
                label: String::new(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:08Z".into(),
            event: GatewayEvent::UserAdded {
                user_id: "o3".into(),
                name: "Gone".into(),
            },
        },
        LoggedEvent {
            at: "2026-08-17T00:00:09Z".into(),
            event: GatewayEvent::UserRemoved {
                user_id: "o3".into(),
            },
        },
    ]);
    assert_eq!(directory, expected);

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert!(!rewritten.contains("perator"), "{rewritten}");
    let backup = dir
        .path()
        .join(format!("{LOG_FILE}.{PRE_USER_RENAME_SUFFIX}"));
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), PRE_RENAME_LOG);

    assert_eq!(reopen(dir.path()), expected);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), rewritten);
}

#[test]
fn the_rename_keeps_a_torn_tail_for_the_repair_to_cut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE);
    let torn = format!("{PRE_RENAME_LOG}{{\"at\":\"2026-08-17T00:00:10Z\",\"ev");
    std::fs::write(&path, torn).unwrap();
    let (_, directory, opened) = open(dir.path(), None).unwrap();
    assert_eq!(opened, Opened::RepairedTornTail);
    assert_eq!(directory.users.len(), 2);
}

fn authorizes(directory: &Directory, credential: &str) -> bool {
    const NAME: &str = "lucidos_device_test";
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::COOKIE,
        format!("{NAME}={credential}").parse().unwrap(),
    );
    let (authorization, _) = auth::authorize_with_match(
        &headers,
        "local-token",
        &directory.devices,
        NAME,
        auth::CookieForm::Plain,
    );
    matches!(authorization, auth::Authorization::Device { .. })
}

#[test]
fn the_device_cut_revokes_every_device_once_and_keeps_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let (log, mut live, _) = open(dir.path(), None).unwrap();
    record(&log, &mut live, |d| {
        d.pair("d1", "Phone", &auth::digest("cred-1"), None)
            .unwrap()
    });
    record(&log, &mut live, |d| d.add_user("Sam").unwrap());
    let sam = live.users[1].id.clone();
    record(&log, &mut live, |d| {
        d.pair("d2", "Laptop", &auth::digest("cred-2"), Some(&sam))
            .unwrap()
    });
    record(&log, &mut live, |d| {
        d.add_email(&sam, "sam@example.com").unwrap()
    });
    let users = live.users.clone();

    let remote = crate::auth::remote_gateways_path(dir.path());
    std::fs::write(&remote, "{\"relay\":\"pairing\"}\n").unwrap();
    let migrated = dir.path().join(format!(
        "{}.{MIGRATED_SUFFIX}",
        lucidos_home::private::PAIRED_DEVICES
    ));
    std::fs::write(&migrated, "{}").unwrap();
    let legacy = dir.path().join("legacy.json");
    std::fs::write(&legacy, "{}").unwrap();
    assert!(authorizes(&live, "cred-1"));

    let cut = cut_devices_once(&log, &mut live, dir.path(), Some(&legacy)).unwrap();
    assert_eq!(cut, Some(2));
    assert!(live.devices.devices.is_empty());
    assert!(
        !authorizes(&live, "cred-1"),
        "a pre-upgrade credential is refused"
    );
    assert_eq!(live.users, users, "users and their emails stay");
    assert_eq!(reopen(dir.path()), live, "the cut is in the log");
    assert!(!migrated.exists() && !legacy.exists());
    assert_eq!(
        std::fs::read_to_string(&remote).unwrap(),
        "{\"relay\":\"pairing\"}\n",
        "the relay store is byte-identical"
    );

    record(&log, &mut live, |d| {
        d.pair("d3", "Tablet", &auth::digest("cred-3"), None)
            .unwrap()
    });
    let again = cut_devices_once(&log, &mut live, dir.path(), Some(&legacy)).unwrap();
    assert_eq!(again, None);
    assert_eq!(live.devices.devices.len(), 1);
}

#[test]
fn the_device_cut_revokes_what_the_same_boot_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("legacy.json");
    PairedDevices {
        devices: vec![device("d1", "cred-1", None)],
    }
    .save(&legacy)
    .unwrap();
    let gateway = dir.path().join("gw");

    let (log, mut live, opened) = open(&gateway, Some(&legacy)).unwrap();
    assert_eq!(opened, Opened::Migrated(1));
    assert_eq!(
        cut_devices_once(&log, &mut live, &gateway, Some(&legacy)).unwrap(),
        Some(1)
    );
    assert!(live.devices.devices.is_empty());
    assert!(!legacy.exists(), "the old seed is gone");
    assert_eq!(live.users.len(), 1, "the migrated user stays");
}

#[test]
fn the_device_cut_on_a_fresh_install_only_writes_its_marker() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = dir.path().join("gw");
    let (log, mut live, _) = open(&gateway, None).unwrap();
    assert_eq!(
        cut_devices_once(&log, &mut live, &gateway, None).unwrap(),
        Some(0)
    );
    assert!(!log.path().exists());
    assert!(gateway.join(DEVICE_CUT_MARKER).exists());
}
