use super::*;
use crate::engine::thread_events::ReactionSide;
use crate::gateway_users::{RelayedUser, User};

fn people() -> UserSnapshot {
    UserSnapshot {
        users: vec![User {
            id: "alice".into(),
            name: "Alice".into(),
            emails: vec!["alice@example.com".into()],
            device_ids: vec!["phone".into(), "desktop".into()],
        }],
        relayed: vec![RelayedUser {
            device_id: "remote".into(),
            user_id: "relay".into(),
            name: "Alice".into(),
            via: "gateway".into(),
            emails: vec!["alice@example.com".into()],
        }],
    }
}

#[test]
fn reaction_identity_survives_merge_and_reassignment() {
    let mut users = people();
    let phone = human(&users, "phone");
    assert!(matches!(&phone, Reactor::Human {user_id: Some(id), ..} if id == "alice"));
    let old = Reactor::Human {
        device_id: "remote".into(),
        user_id: Some("relay".into()),
    };
    users.users[0].device_ids.remove(0);
    users.users.push(User {
        id: "bob".into(),
        name: "Bob".into(),
        emails: vec![],
        device_ids: vec!["phone".into()],
    });
    assert_eq!(owner(&users, &phone), owner(&users, &old));
    assert_ne!(
        owner(&users, &phone),
        owner(&users, &human(&users, "phone"))
    );
}

#[test]
fn reaction_replay_groups_late_mappings_and_retains_retry_outcomes() {
    let users = people();
    let viewer = human(&users, "desktop");
    let target = ReactionTarget {
        turn_event_id: Uuid::new_v4(),
        side: ReactionSide::Reply,
    };
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let mut history = Reactions::new(&users);
    for (id, device) in ids.into_iter().zip(["phone", "desktop"]) {
        history
            .apply(
                id,
                Utc::now(),
                ThreadEvent::ReactionAdded {
                    target,
                    emoji: "👍".into(),
                    reactor: human(&UserSnapshot::default(), device),
                    wakes: true,
                    request_id: device.into(),
                    reply_event_id: None,
                },
            )
            .unwrap();
    }
    let groups = history.groups(&viewer);
    assert_eq!(groups.len(), 1);
    assert!(groups[0].mine);
    assert_eq!(groups[0].reaction_event_ids, ids);
    history
        .apply(
            Uuid::new_v4(),
            Utc::now(),
            ThreadEvent::ReactionJoined {
                reaction_event_id: ids[0],
                request_id: "join".into(),
            },
        )
        .unwrap();
    let remove = ThreadEvent::ReactionRemoved {
        reaction_event_ids: ids.to_vec(),
    };
    history
        .apply(Uuid::new_v4(), Utc::now(), remove.clone())
        .unwrap();
    assert!(history.groups(&viewer).is_empty());
    for key in ["phone", "join"] {
        assert_eq!(history.retry(&viewer, key).unwrap().id, ids[0]);
    }
    let new_id = Uuid::new_v4();
    history
        .apply(
            new_id,
            Utc::now(),
            ThreadEvent::ReactionAdded {
                target,
                emoji: "👍".into(),
                reactor: viewer.clone(),
                wakes: true,
                request_id: "new".into(),
                reply_event_id: None,
            },
        )
        .unwrap();
    history.apply(Uuid::new_v4(), Utc::now(), remove).unwrap();
    assert_eq!(history.groups(&viewer)[0].reaction_event_ids, [new_id]);
}
