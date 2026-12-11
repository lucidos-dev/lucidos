use super::*;
use serde_json::json;

const PUBLIC_KEY: &str = "RWRmaXh0dXJlIdCrUBcvO8zIxJ7phZM3NvAxnHTjZqKkQ3mB7PGRnhds";
const WRONG_KEY: &str = "RWRmaXh0dXJlIdCrUBcvO8zIxJ7phZM3NvAxnHTjZqKkQ3mB7PGRnhdt";
// Same Ed25519 key bytes as PUBLIC_KEY, with a distinct 8-byte key ID ("otherkey").
const OTHER_KEY_ID: &str = "RWRvdGhlcmtledCrUBcvO8zIxJ7phZM3NvAxnHTjZqKkQ3mB7PGRnhds";
const SIGNED_FEED: &[u8] =
    br#"{"schema":1,"serial":42,"issued_at":"2026-01-01T00:00:00Z","agents":{}}"#;
const SIGNATURE: &str = concat!(
    "untrusted comment: test fixture\n",
    "RURmaXh0dXJlIYbh14gtvr1qx+4Nsp6nwn70YfY1Pe/2t0NphU0PFrOzst2AlPsFiLf4pi+t4kvKIYaIE2Ewnw8ulx8dfnH/DgU=\n",
    "trusted comment: verdict fixture\n",
    "QhUaHZSD7fkH3LeAmpNdjb+a+dy1tbFuQRZ/fqbK1WiZP5FKD0hWMYdf5BhG2Cqr3WB28ZnGh3lajEmUtW9mCQ==\n",
);

#[test]
fn verifies_signed_bytes_and_rejects_a_tampered_cache() {
    let keys = [PUBLIC_KEY];
    let feed = verify_with_keys(SIGNED_FEED, SIGNATURE, &keys).unwrap();
    assert_eq!(feed.feed().serial, 42);

    let mut tampered = SIGNED_FEED.to_vec();
    let offset = tampered.iter().position(|byte| *byte == b'4').unwrap();
    tampered[offset] = b'5';
    assert!(matches!(
        verify_with_keys(&tampered, SIGNATURE, &keys),
        Err(VerifyError::Invalid(_))
    ));
    assert!(matches!(
        verify_with_keys(SIGNED_FEED, SIGNATURE, &[WRONG_KEY]),
        Err(VerifyError::Invalid(_))
    ));
    assert!(matches!(
        verify_with_keys(SIGNED_FEED, SIGNATURE, &[OTHER_KEY_ID]),
        Err(VerifyError::UntrustedKey)
    ));
    assert!(VerifiedFeed::verify(SIGNED_FEED, SIGNATURE).is_err());
}

#[test]
fn rejects_an_unknown_schema_and_a_replayed_serial() {
    let mut old: serde_json::Value = serde_json::from_slice(SIGNED_FEED).unwrap();
    old["schema"] = json!(2);
    assert!(parse(&serde_json::to_vec(&old).unwrap()).is_err());

    old["schema"] = json!(1);
    old["serial"] = json!(41);
    let old = parse(&serde_json::to_vec(&old).unwrap()).unwrap();
    let current = verify_with_keys(SIGNED_FEED, SIGNATURE, &[PUBLIC_KEY]).unwrap();
    let old = VerifiedFeed(old);
    assert!(old.check_successor(&current).is_err());
    assert!(current.check_successor(&old).is_ok());
    assert!(current.check_successor(&current).is_ok());

    let mut conflicting = current.feed().clone();
    conflicting
        .agents
        .insert("codex".into(), AgentVerdicts::default());
    assert!(VerifiedFeed(conflicting).check_successor(&current).is_err());
}

fn version(patch: u64) -> Version {
    Version::new(1, 0, patch)
}

fn digest(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn artifact(ch: char) -> serde_json::Value {
    json!({"sha256": digest(ch), "size_bytes": 4096})
}

fn artifacts(darwin: char, linux: char) -> serde_json::Value {
    json!({"darwin-arm64": artifact(darwin), "linux-x64": artifact(linux)})
}

fn feed() -> VerifiedFeed {
    let document = json!({
        "schema": 1,
        "serial": 5,
        "issued_at": "2026-01-01T00:00:00Z",
        "agents": {
            "claude-code": {
                "latest_upstream": "1.0.5",
                "verified": [
                    {"version": "1.0.1", "protocol_revision": 1, "artifacts": artifacts('1', 'a')},
                    {"version": "1.0.2", "protocol_revision": 1, "artifacts": artifacts('2', 'b')},
                    {"version": "1.0.3", "protocol_revision": 2, "artifacts": artifacts('3', 'c')},
                    {"version": "1.0.4", "protocol_revision": 1, "artifacts": artifacts('4', 'd')}
                ],
                "withdrawn": [{"version": "1.0.4", "reason": "Session failed"}]
            }
        }
    });
    VerifiedFeed(parse(&serde_json::to_vec(&document).unwrap()).unwrap())
}

#[test]
fn rejects_missing_or_malformed_artifact_digests() {
    let mut with_url = artifact('a');
    with_url["url"] = json!("https://example.org/agent");
    for bad_artifacts in [
        json!({}),
        json!({"": artifact('a')}),
        json!({" darwin-arm64": artifact('a')}),
        json!({"darwin-arm64": {"sha256": "abc", "size_bytes": 4096}}),
        json!({"darwin-arm64": artifact('A')}),
        json!({"darwin-arm64": artifact('g')}),
        json!({"darwin-arm64": {"sha256": digest('a')}}),
        json!({"darwin-arm64": {"sha256": digest('a'), "size_bytes": 0}}),
        json!({"darwin-arm64": {"sha256": digest('a'), "size_bytes": MAX_DOWNLOAD_BYTES + 1}}),
        json!({"darwin-arm64": with_url}),
    ] {
        let document = json!({
            "schema": 1,
            "serial": 1,
            "issued_at": "2026-01-01T00:00:00Z",
            "agents": {
                "claude-code": {
                    "verified": [{
                        "version": "1.0.1",
                        "protocol_revision": 1,
                        "artifacts": bad_artifacts
                    }],
                    "withdrawn": []
                }
            }
        });
        assert!(parse(&serde_json::to_vec(&document).unwrap()).is_err());
    }
}

#[test]
fn selection_distinguishes_held_releases_from_update_targets() {
    let feed = feed();
    let installed = version(1);
    let cases = [
        (2, 1, Some((2, digest('2'))), None),
        (3, 2, Some((3, digest('3'))), None),
        (
            3,
            1,
            Some((2, digest('2'))),
            Some(HoldReason::NeedsNewerLucidos),
        ),
        (4, 1, Some((2, digest('2'))), Some(HoldReason::Withdrawn)),
        (5, 1, Some((2, digest('2'))), Some(HoldReason::NotVerified)),
    ];
    for (latest, revision, selected, hold) in cases {
        let latest = version(latest);
        let decision = target(
            "claude-code",
            Some(&installed),
            Some(&latest),
            revision,
            "darwin-arm64",
            None,
            Some(&feed),
        );
        assert_eq!(
            decision.version.cloned(),
            selected.as_ref().map(|(v, _)| version(*v))
        );
        assert_eq!(
            decision.sha256,
            selected.as_ref().map(|(_, sha)| sha.as_str())
        );
        assert_eq!(decision.hold.map(|(_, reason)| reason), hold);
    }
}

#[test]
fn selection_uses_the_signed_latest_hint_without_an_upstream_lookup() {
    let feed = feed();
    let installed = version(1);
    let decision = target(
        "claude-code",
        Some(&installed),
        None,
        1,
        "darwin-arm64",
        None,
        Some(&feed),
    );
    assert_eq!(decision.version, Some(&version(2)));
    assert_eq!(decision.hold, Some((&version(5), HoldReason::NotVerified)));
}

#[test]
fn missing_platform_digest_holds_release_and_falls_back_to_signed_target() {
    let document = json!({
        "schema": 1,
        "serial": 5,
        "issued_at": "2026-01-01T00:00:00Z",
        "agents": {
            "claude-code": {
                "verified": [
                    {
                        "version": "1.0.2",
                        "protocol_revision": 1,
                        "artifacts": {
                            "darwin-arm64": artifact('2'),
                            "linux-arm64": artifact('e')
                        }
                    },
                    {
                        "version": "1.0.3",
                        "protocol_revision": 1,
                        "artifacts": {
                            "darwin-arm64": artifact('3')
                        }
                    }
                ],
                "withdrawn": []
            }
        }
    });
    let feed = VerifiedFeed(parse(&serde_json::to_vec(&document).unwrap()).unwrap());
    let installed = version(1);
    let latest = version(3);
    let decision = target(
        "claude-code",
        Some(&installed),
        Some(&latest),
        1,
        "linux-arm64",
        None,
        Some(&feed),
    );
    assert_eq!(decision.version, Some(&version(2)));
    assert_eq!(decision.sha256, Some(digest('e').as_str()));
    assert_eq!(decision.size_bytes, Some(4096));
    assert_eq!(decision.hold, Some((&latest, HoldReason::NotVerified)));
    assert_eq!(
        feed.expected_artifact("claude-code", &version(2), 1, "linux-arm64"),
        Some(&ArtifactDigest {
            sha256: digest('e'),
            size_bytes: 4096
        })
    );
    assert_eq!(
        feed.expected_artifact("claude-code", &version(3), 1, "linux-arm64"),
        None
    );
}

#[test]
fn absence_of_a_feed_holds_and_a_skip_preserves_the_manual_target() {
    let feed = feed();
    let latest = version(2);
    let absent = target(
        "claude-code",
        None,
        Some(&latest),
        1,
        "darwin-arm64",
        None,
        None,
    );
    assert_eq!(absent.version, None);
    assert_eq!(absent.sha256, None);
    assert_eq!(
        absent.hold,
        Some((&latest, HoldReason::VerdictsUnavailable))
    );

    let skipped = target(
        "claude-code",
        None,
        Some(&latest),
        1,
        "darwin-arm64",
        Some(&latest),
        Some(&feed),
    );
    assert_eq!(skipped.version, Some(&latest));
    assert_eq!(skipped.sha256, Some(digest('2').as_str()));
    assert!(skipped.skipped);
}

#[test]
fn withdrawal_selects_the_newest_compatible_release_and_ignores_skips() {
    let feed = feed();
    let installed = version(4);
    let skipped = version(2);
    let rollback = target(
        "claude-code",
        Some(&installed),
        None,
        1,
        "linux-x64",
        Some(&skipped),
        Some(&feed),
    );
    assert_eq!(rollback.version, Some(&skipped));
    assert_eq!(rollback.sha256, Some(digest('b').as_str()));
    assert_eq!(rollback.withdrawal, Some("Session failed"));
    assert_eq!(rollback.hold, Some((&installed, HoldReason::Withdrawn)));
    assert!(!rollback.skipped);
    assert_eq!(
        feed.expected_artifact("claude-code", &installed, 1, "linux-x64"),
        None
    );
}

#[test]
fn healthy_install_never_selects_a_downgrade() {
    let feed = feed();
    let installed = version(5);
    let selection = target(
        "claude-code",
        Some(&installed),
        None,
        1,
        "darwin-arm64",
        None,
        Some(&feed),
    );
    assert_eq!(selection.version, None);
    assert_eq!(selection.sha256, None);
    assert_eq!(selection.hold, None);
}

#[test]
fn production_has_valid_trusted_keys() {
    assert!(has_trusted_keys());
    for key in TRUSTED_KEYS {
        PublicKey::from_base64(key).expect("invalid production verdict-feed public key");
    }
}

#[test]
fn trusted_keys_stay_a_compile_time_const_with_no_runtime_override() {
    let source = include_str!("../verdicts.rs");
    assert!(source.contains("const TRUSTED_KEYS: &[&str] ="));
    assert!(!source.contains("std::env"));
    assert!(!source.contains("env::var"));
}
