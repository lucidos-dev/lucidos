use crate::BoxError;
use lucidos_home::disposable::{Claim, Scope};

pub fn from_args(args: Vec<std::ffi::OsString>) -> Result<Option<Scope>, BoxError> {
    let Some(claim) = Claim::ALL
        .into_iter()
        .find(|claim| args.iter().any(|arg| arg == claim.gateway_flag()))
    else {
        return Ok(None);
    };
    if args.len() != 2 || args[0] != claim.gateway_flag() {
        return Err("expected --disposable <fresh-scope> or --disposable-resume <scope>".into());
    }
    let scope = Scope::open(std::path::Path::new(&args[1]))?;
    for (key, expected) in [
        ("HOME", scope.home()),
        ("LUCIDOS_PRIVATE_DIR", scope.private_dir()),
        ("LUCIDOS_GATEWAY_DATA", scope.app_data()),
    ] {
        if std::env::var_os(key).as_deref() != Some(expected.as_os_str()) {
            return Err(format!("{key} does not match disposable scope").into());
        }
    }
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("LUCIDOS_")
            && !matches!(
                key.as_ref(),
                "LUCIDOS_PRIVATE_DIR"
                    | "LUCIDOS_AGENT_SANDBOXED"
                    | "LUCIDOS_SECRET_KEY_STORE"
                    | "LUCIDOS_GATEWAY_DATA"
                    | "LUCIDOS_API_PORT"
                    | "LUCIDOS_GATEWAY_PG_BACKEND"
                    | "LUCIDOS_PG_BIN_DIR"
                    | "LUCIDOS_PG_LIB_DIR"
                    | "LUCIDOS_ENGINE_BIN"
                    | "LUCIDOS_CLI_BIN"
                    | "LUCIDOS_STATIC_DIR"
                    | "LUCIDOS_SDK_DIR"
                    | "LUCIDOS_SYSTEM_KNOWHOW_DIR"
                    | "LUCIDOS_SYSTEM_WIDGETS_DIR"
                    | "LUCIDOS_BOOT_WITHOUT_PROVIDER"
                    | "LUCIDOS_PACKAGED"
                    | "LUCIDOS_GATEWAY_BIND_ADDR"
                    | "LUCIDOS_HOOK_PORT"
                    | "LUCIDOS_PUBLIC_PORT"
            )
        {
            return Err(format!("{key} is forbidden in disposable mode").into());
        }
    }
    for key in [
        "DATABASE_URL",
        "PGHOST",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGDATABASE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ] {
        if std::env::var_os(key).is_some() {
            return Err(format!("{key} is forbidden in disposable mode").into());
        }
    }
    if std::env::var_os("FASTEMBED_CACHE_DIR").as_deref()
        != Some(scope.app_data().join("fastembed").as_os_str())
    {
        return Err("disposable cache must be inside its scope".into());
    }
    for (key, value) in [
        ("LUCIDOS_GATEWAY_PG_BACKEND", "embedded"),
        ("LUCIDOS_PACKAGED", "1"),
        ("LUCIDOS_SECRET_KEY_STORE", "file"),
        ("LUCIDOS_GATEWAY_BIND_ADDR", "127.0.0.1"),
        ("LUCIDOS_HOOK_PORT", "0"),
        ("LUCIDOS_PUBLIC_PORT", "0"),
    ] {
        if std::env::var(key).as_deref() != Ok(value) {
            return Err(format!("disposable mode requires {key}={value}").into());
        }
    }
    if std::env::var_os("LUCIDOS_AGENT_SANDBOXED").is_some_and(|value| value != "1") {
        return Err("invalid inherited sandbox marker".into());
    }
    if unsafe { libc::getpgrp() } != std::process::id() as i32 {
        return Err("disposable gateway must own its process group".into());
    }
    if scope.supervisor_pid()? != unsafe { libc::getppid() } as u32 {
        return Err("disposable gateway has no owning supervisor".into());
    }
    scope.claim(claim)?;
    Ok(Some(scope))
}

/// Gateway API routes whose effects stay inside the scope. `:id` stands for
/// one segment of `[A-Za-z0-9_-]`. Normal authentication still runs after the
/// boundary, so admission here grants nothing on its own.
const SCOPE_LOCAL_API: &[(&str, &str)] = &[
    ("GET", "health"),
    ("GET", "auth/users"),
    ("GET", "auth/session"),
    ("POST", "auth/pair"),
    ("POST", "auth/pairing-code"),
    ("GET", "auth/devices"),
    ("DELETE", "auth/devices/:id"),
    ("PUT", "auth/devices/:id/name"),
    ("GET", "auth/device-names"),
    ("GET", "auth/device-directory"),
    ("POST", "auth/device-names/import"),
    ("GET", "auth/pairing-requests"),
    ("POST", "auth/pairing-requests/:id/allow"),
    ("POST", "auth/pairing-requests/:id/decline"),
    ("GET", "auth/approval-keys/status"),
    ("POST", "auth/approval-keys/webauthn/enroll/options"),
    ("POST", "auth/approval-keys/webauthn/enroll/finish"),
    ("POST", "auth/approval-keys/webauthn/assert/options"),
    ("POST", "auth/approval-keys/webauthn/assert/finish"),
    ("POST", "auth/approval-keys/oob/request"),
    ("PUT", "auth/approval-keys/oob/request/:id"),
    ("DELETE", "auth/approval-keys/oob/request/:id"),
    ("GET", "auth/approval-keys/oob/pending"),
    ("GET", "auth/approval-keys/oob/pending/events"),
    ("GET", "auth/approval-keys/oob/status/:id"),
    ("POST", "auth/approval-keys/oob/confirm"),
    ("GET", "control/workspaces"),
    ("POST", "control/workspaces"),
    ("POST", "control/workspaces/restore"),
    ("POST", "control/workspaces/:id/boot-phase"),
    ("POST", "control/workspaces/:id/boot-failure"),
    ("POST", "control/workspaces/:id/restart"),
    ("GET", "control/restore-status"),
    ("DELETE", "control/restore-status"),
    ("GET", "control/gateway/status"),
    ("GET", "control/badge-events"),
    ("GET", "control/slowness"),
    ("GET", "control/trash"),
    ("POST", "control/restore-uploads"),
    ("HEAD", "control/restore-uploads/:id"),
    ("PATCH", "control/restore-uploads/:id"),
    ("DELETE", "control/restore-uploads/:id"),
    ("GET", "remote-workspaces"),
    ("POST", "internal/client-log"),
    ("POST", "internal/client-logs"),
];

fn segment_matches(pattern: &str, segment: &str) -> bool {
    if pattern == ":id" {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    } else {
        pattern == segment
    }
}

fn route_matches(pattern: &str, route: &str) -> bool {
    let (mut pattern, mut route) = (pattern.split('/'), route.split('/'));
    loop {
        match (pattern.next(), route.next()) {
            (None, None) => return true,
            (Some(p), Some(r)) if segment_matches(p, r) => {}
            _ => return false,
        }
    }
}

fn picker_static_allowed(method: &str, rest: &str) -> bool {
    matches!(method, "GET" | "HEAD")
        && !rest.starts_with("api/")
        && rest != "updates"
        && !rest.starts_with("updates/")
        && rest != "remote-client"
        && rest
            .split(['/', '\\'])
            .all(|segment| segment != "." && segment != "..")
}

pub fn request_allowed(method: &str, path: &str) -> bool {
    if path.contains('%') {
        return false;
    }
    if let Some(route) = path.strip_prefix("/~/api/v1/") {
        return SCOPE_LOCAL_API
            .iter()
            .any(|(allowed, pattern)| *allowed == method && route_matches(pattern, route));
    }
    if let Some(rest) = path.strip_prefix("/~/") {
        return picker_static_allowed(method, rest);
    }
    !path.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creation_listing_boot_callbacks_and_workspace_traffic_stay_admitted() {
        for (method, path) in [
            ("GET", "/~/"),
            ("GET", "/~/api/v1/health"),
            ("GET", "/~/api/v1/auth/users"),
            ("GET", "/~/api/v1/control/workspaces"),
            ("POST", "/~/api/v1/control/workspaces"),
            ("POST", "/~/api/v1/control/workspaces/smoke/boot-phase"),
            ("POST", "/~/api/v1/control/workspaces/smoke/boot-failure"),
            ("PUT", "/~/api/v1/auth/approval-keys/oob/request/oob_Ab-9_x"),
            ("POST", "/smoke/api/v1/triggers"),
        ] {
            assert!(request_allowed(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("POST", "/~/api/v1/auth/users"),
            ("DELETE", "/~/api/v1/control/workspaces/smoke"),
            ("GET", "/~/api/v1/health/"),
            ("GET", "/~/api/v1/internal/client-log"),
            ("GET", "/smoke%2f/api/v1/health"),
        ] {
            assert!(!request_allowed(method, path), "{method} {path}");
        }
    }
    const PICKER_BUNDLE: [&str; 8] = [
        "/~/assets/index-AbC123.js",
        "/~/assets/index-AbC123.css",
        "/~/manifest.json",
        "/~/favicon.svg",
        "/~/favicon-48.png",
        "/~/icons/apple-touch-icon.png",
        "/~/splash/splash-750x1334.png",
        "/~/sw.js",
    ];

    #[test]
    fn the_picker_bundle_is_admitted_for_reads_only() {
        for path in PICKER_BUNDLE {
            assert!(request_allowed("GET", path), "{path}");
            assert!(request_allowed("HEAD", path), "{path}");
            assert!(!request_allowed("POST", path), "{path}");
        }
        for path in [
            "/~/updates/local/latest.json",
            "/~/remote-client",
            "/~/assets/../api/v1/control/installs",
            "/~/assets/%2e%2e/api",
        ] {
            assert!(!request_allowed("GET", path), "{path}");
        }
    }

    const SCOPE_LOCAL_ROUTES: [(&str, &str); 39] = [
        ("GET", "/~/api/v1/auth/device-directory"),
        ("GET", "/~/api/v1/auth/session"),
        ("POST", "/~/api/v1/auth/pair"),
        ("POST", "/~/api/v1/auth/pairing-code"),
        ("GET", "/~/api/v1/auth/devices"),
        ("DELETE", "/~/api/v1/auth/devices/dev-0a1b"),
        ("PUT", "/~/api/v1/auth/devices/dev-0a1b/name"),
        ("GET", "/~/api/v1/auth/device-names"),
        ("POST", "/~/api/v1/auth/device-names/import"),
        ("GET", "/~/api/v1/auth/pairing-requests"),
        ("POST", "/~/api/v1/auth/pairing-requests/req-1/allow"),
        ("POST", "/~/api/v1/auth/pairing-requests/req-1/decline"),
        ("GET", "/~/api/v1/auth/approval-keys/status"),
        (
            "POST",
            "/~/api/v1/auth/approval-keys/webauthn/enroll/options",
        ),
        (
            "POST",
            "/~/api/v1/auth/approval-keys/webauthn/enroll/finish",
        ),
        (
            "POST",
            "/~/api/v1/auth/approval-keys/webauthn/assert/options",
        ),
        (
            "POST",
            "/~/api/v1/auth/approval-keys/webauthn/assert/finish",
        ),
        ("POST", "/~/api/v1/auth/approval-keys/oob/request"),
        ("PUT", "/~/api/v1/auth/approval-keys/oob/request/c-1"),
        ("DELETE", "/~/api/v1/auth/approval-keys/oob/request/c-1"),
        ("GET", "/~/api/v1/auth/approval-keys/oob/pending"),
        ("GET", "/~/api/v1/auth/approval-keys/oob/pending/events"),
        ("GET", "/~/api/v1/auth/approval-keys/oob/status/c-1"),
        ("POST", "/~/api/v1/auth/approval-keys/oob/confirm"),
        ("GET", "/~/api/v1/control/restore-status"),
        ("DELETE", "/~/api/v1/control/restore-status"),
        ("GET", "/~/api/v1/control/gateway/status"),
        ("GET", "/~/api/v1/control/badge-events"),
        ("GET", "/~/api/v1/control/slowness"),
        ("GET", "/~/api/v1/control/trash"),
        ("POST", "/~/api/v1/control/restore-uploads"),
        ("HEAD", "/~/api/v1/control/restore-uploads/0123abcd"),
        ("PATCH", "/~/api/v1/control/restore-uploads/0123abcd"),
        ("DELETE", "/~/api/v1/control/restore-uploads/0123abcd"),
        ("POST", "/~/api/v1/control/workspaces/restore"),
        ("POST", "/~/api/v1/control/workspaces/smoke/restart"),
        ("GET", "/~/api/v1/remote-workspaces"),
        ("POST", "/~/api/v1/internal/client-log"),
        ("POST", "/~/api/v1/internal/client-logs"),
    ];

    #[test]
    fn scope_local_product_routes_are_admitted() {
        for (method, path) in SCOPE_LOCAL_ROUTES {
            assert!(request_allowed(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "/~/api/v1/auth/pair"),
            ("POST", "/~/api/v1/auth/devices"),
            ("DELETE", "/~/api/v1/auth/devices/a/b"),
            ("POST", "/~/api/v1/auth/pairing-requests/../allow"),
            ("POST", "/~/api/v1/auth/approval-keys/register-local"),
            ("PUT", "/~/api/v1/control/trash"),
            (
                "POST",
                "/~/api/v1/control/workspaces/smoke/snapshot-restore",
            ),
            ("POST", "/~/api/v1/remote-workspaces"),
            ("GET", "/~/api/v1/internal/client-logs"),
            ("POST", "/~/api/v1/internal/client-log/extra"),
        ] {
            assert!(!request_allowed(method, path), "{method} {path}");
        }
    }

    const HOST_REACHING_ROUTES: [(&str, &str); 29] = [
        ("POST", "/~/api/v1/control/workspaces/adopt"),
        ("POST", "/~/api/v1/control/gateway/reload"),
        ("POST", "/~/api/v1/control/gateway/check-updates"),
        ("PUT", "/~/api/v1/control/release-check"),
        ("GET", "/~/updates/local/latest.json"),
        ("POST", "/~/api/v1/remote-gateways"),
        ("GET", "/~/api/v1/remote-gateways"),
        ("POST", "/~/api/v1/remote-workspaces/demo@peer/start"),
        ("POST", "/~/api/v1/workspace-calls"),
        ("POST", "/~/api/v1/workspace-operations"),
        ("GET", "/~/api/v1/control/installs"),
        ("GET", "/~/api/v1/control/workspace-location"),
        ("GET", "/~/api/v1/control/network-config"),
        ("PUT", "/~/api/v1/control/network-config"),
        ("GET", "/~/api/v1/control/external-address"),
        ("PUT", "/~/api/v1/control/external-address"),
        ("GET", "/~/api/v1/control/tailnet-status"),
        ("GET", "/~/api/v1/control/tls"),
        ("POST", "/~/api/v1/control/desktop-client/heartbeat"),
        ("POST", "/~/api/v1/control/desktop-client/restart-intent"),
        ("POST", "/~/api/v1/control/update-relay"),
        ("POST", "/~/api/v1/control/engine-builds/switch-running"),
        (
            "POST",
            "/~/api/v1/control/workspaces/smoke/snapshot-restore",
        ),
        (
            "POST",
            "/~/api/v1/control/workspaces/smoke/snapshot-restore-caller",
        ),
        ("POST", "/~/api/gateway/pair"),
        ("POST", "/~/api/v1/auth/gateway-pairing-code"),
        ("GET", "/~/api/v1/auth/gateways"),
        ("DELETE", "/~/api/v1/auth/gateways/peer"),
        ("GET", "/remote@example/api/v1/health"),
    ];

    #[test]
    fn host_reaching_routes_stay_refused() {
        for (method, path) in HOST_REACHING_ROUTES {
            assert!(!request_allowed(method, path), "{method} {path}");
        }
    }

    #[test]
    fn partial_or_mixed_launch_contract_is_rejected() {
        assert!(from_args(vec!["--disposable".into()]).is_err());
        assert!(from_args(vec![
            "--disposable".into(),
            "/tmp/run".into(),
            "--restart-after".into()
        ])
        .is_err());
        assert!(from_args(vec![]).unwrap().is_none());
    }

    #[test]
    #[ignore = "subprocess fixture for launch contract tests"]
    fn launch_contract_fixture() {
        let args = vec![
            std::env::var_os("TEST_FLAG").unwrap(),
            std::env::var_os("TEST_SCOPE").unwrap(),
        ];
        let result = from_args(args);
        if std::env::var_os("TEST_EXPECT_ERROR").is_some() {
            assert!(result.is_err());
        } else {
            assert!(result.unwrap().is_some());
        }
    }

    fn launch_contract_child(scope: &Scope, claim: Claim) -> std::process::Command {
        use std::os::unix::process::CommandExt;
        let mut child = scope.command(&std::env::current_exe().unwrap());
        child
            .args([
                "--ignored",
                "--exact",
                "disposable::tests::launch_contract_fixture",
            ])
            .process_group(0)
            .env("TEST_FLAG", claim.gateway_flag())
            .env("TEST_SCOPE", scope.root())
            .env("FASTEMBED_CACHE_DIR", scope.app_data().join("fastembed"))
            .env("LUCIDOS_GATEWAY_PG_BACKEND", "embedded")
            .env("LUCIDOS_PACKAGED", "1")
            .env("LUCIDOS_GATEWAY_BIND_ADDR", "127.0.0.1")
            .env("LUCIDOS_HOOK_PORT", "0")
            .env("LUCIDOS_PUBLIC_PORT", "0");
        child
    }

    #[test]
    fn launch_contract_rejects_inherited_overrides_and_persistent_storage() {
        for variant in [
            "valid",
            "without-sandbox-marker",
            "invalid-sandbox-marker",
            "opt-out",
            "tls",
            "shared-pg",
            "external-home",
            "keychain",
            "missing-key-store",
            "registry",
        ] {
            let scratch = tempfile::tempdir().unwrap();
            let scope = Scope::create(&scratch.path().join("run")).unwrap();
            scope.claim_supervisor().unwrap();
            let mut child = launch_contract_child(&scope, Claim::Fresh);
            match variant {
                "without-sandbox-marker" => {
                    child.env_remove("LUCIDOS_AGENT_SANDBOXED");
                }
                "invalid-sandbox-marker" => {
                    child.env("LUCIDOS_AGENT_SANDBOXED", "0");
                }
                "opt-out" => {
                    child.env("LUCIDOS_ALLOW_WORKTREE_STACK", "1");
                }
                "tls" => {
                    child.env("LUCIDOS_TLS_CERT", "/tmp/external-cert");
                }
                "shared-pg" => {
                    child.env("LUCIDOS_GATEWAY_PG_BACKEND", "docker");
                }
                "external-home" => {
                    child.env("HOME", scratch.path());
                }
                "keychain" => {
                    child.env("LUCIDOS_SECRET_KEY_STORE", "keychain");
                }
                "missing-key-store" => {
                    child.env_remove("LUCIDOS_SECRET_KEY_STORE");
                }
                "registry" => {
                    std::fs::write(scope.app_data().join("workspaces.json"), "{}").unwrap();
                }
                _ => {}
            }
            if !matches!(variant, "valid" | "without-sandbox-marker") {
                child.env("TEST_EXPECT_ERROR", "1");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{variant}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
    #[test]
    fn resume_launch_contract_needs_a_consumed_release_and_its_own_supervisor() {
        for (variant, claim, expect_error) in [
            ("resumed", Claim::Resume, false),
            ("fresh-flag-on-resumed", Claim::Fresh, true),
            ("unconsumed-release", Claim::Resume, true),
            ("never-released", Claim::Resume, true),
            ("stale-supervisor", Claim::Resume, true),
        ] {
            let scratch = tempfile::tempdir().unwrap();
            let scope = Scope::create(&scratch.path().join("run")).unwrap();
            scope.claim_supervisor().unwrap();
            scope.claim_gateway().unwrap();
            std::fs::write(scope.app_data().join("workspaces.json"), "{}").unwrap();
            if variant != "never-released" {
                scope.release().unwrap();
            }
            if matches!(
                variant,
                "resumed" | "fresh-flag-on-resumed" | "stale-supervisor"
            ) {
                scope.resume_supervisor().unwrap();
            }
            if variant == "stale-supervisor" {
                std::fs::write(scope.root().join("supervisor.pid"), "1").unwrap();
            }
            let mut child = launch_contract_child(&scope, claim);
            if expect_error {
                child.env("TEST_EXPECT_ERROR", "1");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{variant}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
}
