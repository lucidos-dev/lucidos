use super::*;
use std::collections::BTreeMap;

const INTENTIONALLY_HIDDEN: &[(&str, &str)] = &[
    (
        "LUCIDOS_PRIVATE_DIR",
        "gateway-owned private boundary, not a script handle",
    ),
    (
        "LUCIDOS_GATEWAY_DATA",
        "gateway state; only workspaces are reopened",
    ),
    (
        "FASTEMBED_CACHE_DIR",
        "engine model cache, not a script handle",
    ),
    (
        "LUCIDOS_ENGINE_BIN",
        "the owner's running engine, in the source store agents cannot read",
    ),
    (
        "LUCIDOS_STATIC_DIR",
        "the owner's served frontend, in the source store agents cannot read",
    ),
    (
        "LAUNCH_SOURCE_DIR",
        "the source store's build tree, set for the launch scripts",
    ),
    (
        "LAUNCH_UPLIFT_DIR",
        "the source store's build output, set for the launch scripts",
    ),
];

fn unreachable(policy: &Policy, env: &BTreeMap<String, String>) -> Vec<String> {
    // INVARIANT: A source install's engine keeps its own build in the private
    // store, which agents never read. The sandbox hides the store, so match by name.
    let in_source_builds = |path: &Path| {
        let names: Vec<_> = path.components().map(|part| part.as_os_str()).collect();
        names.windows(2).any(|pair| {
            pair[0] == lucidos_home::private::DIR_NAME
                && pair[1] == lucidos_home::source_builds::STORES_DIR
        })
    };
    let mut failures = Vec::new();
    for (key, value) in env {
        if INTENTIONALLY_HIDDEN.iter().any(|(name, why)| {
            assert!(!why.is_empty());
            key.as_str() == *name
        }) {
            continue;
        }
        if value.starts_with("postgres://") || value.starts_with("postgresql://") {
            if let Some(socket) = database_socket(value).expect("valid database handle") {
                if policy.hides(&socket) && !policy.resolved().connectable_sockets.contains(&socket)
                {
                    failures.push(key.clone());
                }
            }
        } else {
            let paths = if key.ends_with("PATH") || key.ends_with("_DIRS") {
                std::env::split_paths(value).collect()
            } else {
                vec![PathBuf::from(value)]
            };
            if paths
                .iter()
                .any(|path| path.is_absolute() && policy.hides(path) && !in_source_builds(path))
            {
                failures.push(key.clone());
            }
        }
    }
    failures
}

fn strip_outer_pi_profile(
    env: &mut BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
    agent_dir: &Path,
) {
    if !overrides.contains_key("PI_CODING_AGENT_DIR") {
        env.remove("PI_CODING_AGENT_DIR");
    }
    if let Some(path) = env.get_mut("PATH") {
        let kept = std::env::split_paths(path).filter(|entry| !entry.starts_with(agent_dir));
        if let Ok(joined) = std::env::join_paths(kept) {
            *path = joined.to_string_lossy().into_owned();
        }
    }
}

fn strip_outer_session_env(
    env: &mut BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) {
    if !overrides.contains_key("LUCIDOS_BUILD_SLOT_WAIT_SOCKET") {
        env.remove("LUCIDOS_BUILD_SLOT_WAIT_SOCKET");
    }
    if std::env::var_os("LUCIDOS_THREAD_ID").is_none() {
        return;
    }
    for key in [
        "CLAUDE_CODE_CHILD_NOTES_DIR",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_TMPDIR",
        "LUCIDOS_WORKSPACE",
        "TEMP",
        "TMP",
        "TMPDIR",
        "TMPPREFIX",
    ] {
        if !overrides.contains_key(key) {
            env.remove(key);
        }
    }
}

pub fn assert_spawn_env_reachable(
    workspace: &Path,
    overrides: impl IntoIterator<Item = (String, String)>,
) {
    let overrides: BTreeMap<_, _> = overrides.into_iter().collect();
    assert!(overrides.contains_key(crate::core::LUCIDOS_DATABASE_URL));
    let mut env: BTreeMap<_, _> = std::env::vars().collect();
    env.extend(overrides.clone());
    if let Some(agent_dir) = std::env::var_os("PI_CODING_AGENT_DIR") {
        strip_outer_pi_profile(&mut env, &overrides, Path::new(&agent_dir));
    }
    strip_outer_session_env(&mut env, &overrides);
    let url = &env[crate::core::LUCIDOS_DATABASE_URL];
    let policy = policy_for_database(
        workspace,
        database_socket(url).unwrap().map(VerifiedDatabaseSocket),
    );
    assert!(
        unreachable(&policy, &env).is_empty(),
        "unreachable handles: {:?}",
        unreachable(&policy, &env)
    );

    let hidden = policy.hidden.first().expect("private boundary");
    let mut url = lucidos_pg_url::PgUrl::parse(url).unwrap();
    url.host = lucidos_pg_url::Host::Socket(hidden.join("sandbox-env-probe"));
    let url = url.read_only_url();
    let socket = database_socket(&url).unwrap().unwrap();
    env.insert(crate::core::LUCIDOS_DATABASE_URL.to_string(), url);
    let policy = policy_for_database(workspace, Some(VerifiedDatabaseSocket(socket.clone())));
    assert!(
        policy.hides(&socket),
        "fixture must reproduce the hidden database socket"
    );
    assert!(
        unreachable(&policy, &env).is_empty(),
        "unreachable handles: {:?}",
        unreachable(&policy, &env)
    );
    let mut closed = policy.clone();
    closed.connectable_sockets.clear();
    assert!(unreachable(&closed, &env).contains(&crate::core::LUCIDOS_DATABASE_URL.to_string()));
    env.insert(
        "LUCIDOS_NEW_HANDLE".to_string(),
        hidden.join("new-handle").to_string_lossy().into_owned(),
    );
    assert!(unreachable(&policy, &env).contains(&"LUCIDOS_NEW_HANDLE".to_string()));
}

#[test]
fn strip_outer_pi_profile_removes_only_pi_profile_handles() {
    let profile = PathBuf::from("/tmp/home/.lucidos/pi/profiles/thread/agent");
    let pi_bin = profile.join("bin");
    let other_bin = PathBuf::from("/usr/local/bin");
    let mut env = BTreeMap::from([
        (
            "PI_CODING_AGENT_DIR".to_string(),
            profile.to_string_lossy().into_owned(),
        ),
        (
            "PATH".to_string(),
            std::env::join_paths([&pi_bin, &other_bin])
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ),
    ]);
    strip_outer_pi_profile(&mut env, &BTreeMap::new(), &profile);
    assert!(!env.contains_key("PI_CODING_AGENT_DIR"));
    let paths: Vec<_> = std::env::split_paths(&env["PATH"]).collect();
    assert_eq!(paths, vec![other_bin]);
}
