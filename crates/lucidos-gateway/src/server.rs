//! Gateway state, supervision, lifecycle, and HTTP routing. `fallback` holds
//! the route table (ADR 0014 §2/§3/§10).
//!
//! A workspace slug can never start with the sigil (slugs are `[a-z0-9-]`), so
//! the first path segment is unambiguous with no reserved-word list.

use crate::hook_socket;
use crate::live_connections::{Access, LiveConnections};
use crate::net_config;
use crate::pairing;
use crate::pairing_qr;
use crate::proxy;
use crate::stack::{self, EngineKeeper, Health, StackRuntime, WorkspaceStatus};
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures::future::{BoxFuture, FutureExt, WeakShared};
use lucidos_gateway_base::auth;
use lucidos_gateway_base::boot_failure::BootFailure;
use lucidos_gateway_base::boot_phase::{self, BootPhase};
use lucidos_gateway_base::engine_hop::EngineAddress;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::gateway_event_log::{GatewayEvent, LoggedEvent};
use lucidos_gateway_base::next_boot;
use lucidos_gateway_base::operation_lock::OperationGuard;
use lucidos_gateway_base::registry::{self, Registry, Workspace, REGISTRY_VERSION, SIGIL};
use lucidos_gateway_base::BoxError;
use lucidos_gateway_diagnostics::slowness::{self, ProbeOutcome};
use lucidos_gateway_releases::release_check;
use lucidos_gateway_stamp::{restart_span::GatewayRestartSpan, StampKey};
use lucidos_gateway_storage::postgres::{
    self, PgBackend, PgHandle, ProvisionError, ProvisionErrorKind,
};
use lucidos_gateway_tls as tls;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;
use tower::ServiceExt;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

#[path = "finish_delete.rs"]
mod finish_delete;
#[path = "snapshot_restore.rs"]
mod snapshot_restore;
use lucidos_gateway_storage::{cleanup_actions, workspace_native_resume, workspace_relocation};

/// Build id baked in by `build.rs`: git short SHA plus a hash of any
/// uncommitted gateway-source diff. Deterministic for identical source, so a
/// no-op rebuild does not raise the picker's "new gateway available" badge.
pub const GATEWAY_BUILD_ID: &str = env!("GATEWAY_BUILD_ID");

/// Picker restore status. Running progress is transient; terminal results
/// survive gateway re-exec until dismissed or superseded.
#[derive(Clone, serde::Serialize, Default, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RestoreStatus {
    #[default]
    Idle,
    /// `phase` mirrors the engine CLI's `LUCIDOS_RESTORE_PHASE` ticks (starting,
    /// restoring, decrypting, decompressing, initializing, restoring_db, done).
    Running {
        id: String,
        name: String,
        phase: String,
    },
    /// Registered, and started on a best-effort basis. `warnings` are what
    /// did not come back, such as a pending change branch, for the user.
    Completed {
        result_id: String,
        id: String,
        name: String,
        warnings: Vec<String>,
    },
    /// Failed before committing, so nothing was registered: cleanup removed the
    /// half-provisioned workspace. `error` is the user-facing message.
    Failed {
        result_id: String,
        name: String,
        error: String,
    },
}

#[derive(Default)]
struct PickerRestore {
    running: Option<RunningRestore>,
    // Oldest first, so removing the newest unread result exposes the next.
    unread: Vec<RestoreResult>,
}

struct RunningRestore {
    result_id: String,
    id: String,
    name: String,
    phase: String,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct RestoreResult {
    result_id: String,
    id: String,
    name: String,
    outcome: Result<Vec<String>, String>,
}

impl RestoreResult {
    fn status(&self) -> RestoreStatus {
        match &self.outcome {
            Ok(warnings) => RestoreStatus::Completed {
                result_id: self.result_id.clone(),
                id: self.id.clone(),
                name: self.name.clone(),
                warnings: warnings.clone(),
            },
            Err(error) => RestoreStatus::Failed {
                result_id: self.result_id.clone(),
                name: self.name.clone(),
                error: error.clone(),
            },
        }
    }
}

impl PickerRestore {
    const FILE_NAME: &str = "restore-results.json";

    fn load(app_data: &Path) -> Result<Self, BoxError> {
        let path = app_data.join(Self::FILE_NAME);
        let unread = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                format!(
                    "Invalid restore results at {}: {e}. Move the file aside to start the gateway without those unread results.",
                    path.display()
                )
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(format!(
                    "Cannot read restore results at {}: {e}. Check file access before starting the gateway.",
                    path.display()
                )
                .into());
            }
        };
        Ok(Self {
            running: None,
            unread,
        })
    }

    fn save(app_data: &Path, unread: &[RestoreResult]) -> Result<(), ApiError> {
        let result = (|| -> Result<(), BoxError> {
            lucidos_gateway_base::atomic_file::write_owner_only(
                &app_data.join(Self::FILE_NAME),
                &serde_json::to_vec(unread)?,
            )
        })();
        result.map_err(|e| ApiError::internal(format!("Could not save restore results: {e}")))
    }
}

#[cfg(test)]
mod restore_result_tests {
    use super::*;

    #[test]
    fn invalid_restore_results_explain_how_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PickerRestore::FILE_NAME);
        let contents = b"invalid JSON";
        std::fs::write(&path, contents).unwrap();

        let error = PickerRestore::load(dir.path()).err().unwrap().to_string();
        assert!(error.contains(path.to_str().unwrap()));
        assert!(error.contains("Move the file aside"));
        assert_eq!(std::fs::read(&path).unwrap(), contents);

        std::fs::rename(&path, path.with_extension("saved")).unwrap();
        assert!(PickerRestore::load(dir.path()).unwrap().unread.is_empty());
    }

    fn finish(gateway: &GatewayState, id: &str, name: &str, outcome: Result<Vec<String>, String>) {
        gateway.inner.restore.write().unwrap().running = Some(RunningRestore {
            result_id: format!("{id}-attempt"),
            id: id.into(),
            name: name.into(),
            phase: "starting".into(),
        });
        gateway.finish_picker_restore(outcome);
    }

    #[tokio::test]
    async fn picker_restore_results_survive_gateway_reconstruction() {
        let dir = tempfile::tempdir().unwrap();
        let boot = || GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        let warnings = vec!["A pending branch could not be restored".into()];
        let completed = RestoreStatus::Completed {
            result_id: "first-attempt".into(),
            id: "first".into(),
            name: "First".into(),
            warnings: warnings.clone(),
        };
        let error = "Invalid backup key";
        let failed = RestoreStatus::Failed {
            result_id: "second-attempt".into(),
            name: "Second".into(),
            error: error.into(),
        };

        let gateway = boot();
        finish(&gateway, "first", "First", Ok(warnings));
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(gateway.app_data().join(PickerRestore::FILE_NAME))
            .unwrap()
            .permissions();
        assert_eq!(permissions.mode() & 0o077, 0);
        let gateway = boot();
        assert_eq!(gateway.restore_status(), completed);
        finish(&gateway, "second", "Second", Err(error.into()));
        let gateway = boot();
        assert_eq!(gateway.restore_status(), failed);
        gateway.clear_restore_status("second-attempt").unwrap();
        gateway.clear_restore_status("second-attempt").unwrap();
        let gateway = boot();
        assert_eq!(gateway.restore_status(), completed);

        finish(&gateway, "second", "Second", Err(error.into()));
        let refused = gateway
            .restore_workspace("backup", "key".into(), Some("Second".into()), || {
                Err(ApiError::internal("Archive claim failed"))
            })
            .await;
        assert!(refused.is_err());
        assert_eq!(boot().restore_status(), failed);

        // The spawned restore cannot run until this current-thread test yields.
        gateway
            .restore_workspace("backup", "key".into(), Some("SECOND".into()), || {
                Ok(dir.path().join("claimed-archive"))
            })
            .await
            .unwrap();
        assert!(matches!(
            gateway.restore_status(),
            RestoreStatus::Running { .. }
        ));
        assert!(gateway.clear_restore_status("first-attempt").is_err());
        let gateway = boot();
        assert_eq!(gateway.restore_status(), completed);
        gateway.clear_restore_status("first-attempt").unwrap();
        assert_eq!(boot().restore_status(), RestoreStatus::Idle);
    }

    #[tokio::test]
    async fn duplicate_http_dismissal_leaves_the_next_result_unread() {
        let dir = tempfile::tempdir().unwrap();
        let boot = || GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        let gateway = boot();
        finish(
            &gateway,
            "first",
            "First",
            Err("First restore failed".into()),
        );
        let first = gateway.restore_status();
        finish(&gateway, "second", "Second", Ok(Vec::new()));
        finish(&gateway, "third", "Third", Ok(Vec::new()));
        let third = gateway.restore_status();
        let routes = crate::control::router().with_state(gateway);
        for (uri, expected) in [
            ("/restore-status", StatusCode::BAD_REQUEST),
            (
                "/restore-status?result_id=second-attempt",
                StatusCode::NO_CONTENT,
            ),
            (
                "/restore-status?result_id=second-attempt",
                StatusCode::NO_CONTENT,
            ),
        ] {
            let response = routes
                .clone()
                .oneshot(
                    axum::http::Request::delete(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::BAD_REQUEST {
                let body = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap();
                assert!(String::from_utf8_lossy(&body).contains("Update the picker"));
            }
        }
        let gateway = boot();
        assert_eq!(gateway.restore_status(), third);
        gateway.clear_restore_status("third-attempt").unwrap();
        assert_eq!(boot().restore_status(), first);
    }

    #[tokio::test]
    async fn failed_supersession_keeps_old_result_and_cleans_up_archive() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        finish(&gateway, "test", "Test", Err("Invalid backup key".into()));
        let previous = gateway.restore_status();

        let results = gateway.app_data().join(PickerRestore::FILE_NAME);
        let original = results.with_extension("saved");
        std::fs::rename(&results, &original).unwrap();
        std::fs::create_dir(&results).unwrap();
        let archive = dir.path().join("claimed-archive");
        std::fs::write(&archive, b"archive").unwrap();

        let result = gateway
            .restore_workspace("backup", "key".into(), Some("Test".into()), || {
                Ok(archive.clone())
            })
            .await;
        assert!(result.is_err());
        assert!(!archive.exists());
        assert!(gateway.clear_restore_status("test-attempt").is_err());
        assert_eq!(gateway.restore_status(), previous);

        std::fs::remove_dir(&results).unwrap();
        std::fs::rename(original, results).unwrap();
        let reconstructed = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        assert_eq!(reconstructed.restore_status(), previous);
    }
}

/// The database a restore fills, and what runs it.
struct RestoreDatabase<'a> {
    url: &'a str,
    provenance: stack::DatabaseProvenance<'a>,
}

fn remove_claimed_restore_archive(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] could not remove claimed restore archive: {error}"
        );
    }
}

/// Supervisor cadence + thresholds.
const SUPERVISE_INTERVAL: Duration = Duration::from_secs(2);
/// How long a freshly-(re)spawned engine whose PROCESS is alive has to answer
/// `/api/v1/health` before it counts as wedged. Cold boot runs pgvector init,
/// migrations and embedding warmup, so a still-booting engine must NOT be
/// respawned out from under itself.
const BOOT_GRACE: Duration = Duration::from_secs(120);
/// Minimum gap between respawn attempts for one stack, and the gap before the
/// FIRST retry (see [`respawn_backoff`]).
const RESPAWN_BACKOFF: Duration = Duration::from_secs(5);
/// Ceiling on the grown [`respawn_backoff`], so a workspace waiting out a long
/// external outage still re-checks about once a minute.
const RESPAWN_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Auto-respawn attempts (since last healthy) before a stack is marked
/// unhealthy. Counts EVERY bring-up attempt, a failed Postgres provision
/// included: a workspace that cannot get a database is no more startable than
/// one whose engine keeps exiting.
const RESTART_CAP: u32 = 5;
/// Consecutive missed probes before respawning an engine whose process has
/// EXITED. An engine that is still ALIVE is never culled, whatever the probe
/// says (see [`respawn_decision`]), so there is no separate "slow" threshold.
const DEAD_MISS_THRESHOLD: u32 = 2;
/// Consecutive missed probes before releasing an [`EngineKeeper::External`]
/// stack. Deliberately more patient than [`DEAD_MISS_THRESHOLD`]: nothing
/// improves by dropping a stack quickly. An external launcher that writes no
/// pidfile also leaves a merely BUSY engine looking exactly like an exited one.
const EXTERNAL_RELEASE_MISSES: u32 = 5;
/// How long a workspace may sit in the boot window before the splash escapes to
/// the manual "Back to workspaces" page (see [`proxy::stalled_page`]). Must
/// exceed a legitimate slow first-run boot: [`BOOT_GRACE`] plus migrations and
/// recovery. The embedding model is not part of that budget, since it loads in
/// the background. The escape exists because an alive-but-unreachable engine is
/// never marked `Unhealthy`, so without a time budget the splash would
/// poll forever.
const BOOT_ESCAPE_BUDGET: Duration = Duration::from_secs(240);

#[derive(Clone, Copy)]
struct BootProgress {
    phase: BootPhase,
    since: Instant,
}

pub(crate) const RELOAD_RESTART_SPANS_ENV: &str = "LUCIDOS_RELOAD_RESTART_SPANS";
pub(crate) const RELOAD_METADATA_ENV: &str = "LUCIDOS_GATEWAY_RELOAD_METADATA";

pub(crate) fn restart_timestamp_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EngineStart {
    AdoptOrStart,
    ReplaceDraining,
}

enum RespawnWindow<'a> {
    Fresh(&'a OperationGuard),
    AlreadyDraining(&'a OperationGuard),
    /// The supervisor replaces an idle engine. It holds the stack lock and no
    /// operation lock, so it never waits for the old engine to move the
    /// workspace: a requested restart moves it.
    Refresh,
    Preserve,
}

impl<'a> RespawnWindow<'a> {
    /// The operation lock a move needs, held only by a requested respawn.
    fn moves_legacy_workspace(&self) -> Option<&'a OperationGuard> {
        match self {
            Self::Fresh(operation) | Self::AlreadyDraining(operation) => Some(operation),
            Self::Refresh | Self::Preserve => None,
        }
    }
}

/// Whether a boot window that opened `elapsed` ago has stalled long enough to
/// show the manual escape page instead of the auto-refreshing splash.
fn boot_window_stalled(elapsed: Option<Duration>) -> bool {
    elapsed.is_some_and(|e| e >= BOOT_ESCAPE_BUDGET)
}

/// Sum per-workspace unread counts into the dock-badge total. An unknown count
/// contributes 0, matching the picker's "running workspaces only" rule.
fn sum_unread(counts: impl IntoIterator<Item = Option<u64>>) -> u64 {
    counts.into_iter().flatten().sum()
}

#[derive(PartialEq, Eq, Hash)]
struct DeviceUnreadReadKey {
    /// A replacement stack can reuse a workspace id and start its epochs over.
    workspace_stack: usize,
    device_id: String,
    epoch: u64,
}

type DeviceUnreadRead = BoxFuture<'static, Option<u64>>;

/// Shared, cheaply-cloneable gateway handle.
#[derive(Clone)]
pub struct GatewayState {
    inner: Arc<GatewayInner>,
}

/// Invalidates observations on completion, including cancellation and partial failure.
pub(crate) struct CleanupReviewMutation(GatewayState);

impl Drop for CleanupReviewMutation {
    fn drop(&mut self) {
        let mut cache = self.0.inner.storage.cleanup_review.lock().unwrap();
        cache.mutations -= 1;
        cache.invalidate();
    }
}

/// What a pairing attempt produced, for the handler that answers it.
///
/// Not an `Option`, because each refusal deserves its own answer. Collapsing a
/// throttled or public-channel refusal into "wrong" would send a person
/// mid-pairing hunting a typo that is not there.
pub enum PairingOutcome {
    /// Paired. Carries the credential the device now holds.
    Paired(PairedDevice),
    /// The secret or code was wrong or expired.
    Rejected,
    /// A short code from a public channel (`pairing::Redemption::LocalOnly`).
    LocalOnly,
    /// Too many wrong short codes from this source lately
    /// (`pairing::Redemption::Throttled`).
    Throttled,
    /// Good, and waiting for a paired device's Allow
    /// (`pairing::Redemption::AwaitingOwner`).
    AwaitingOwner,
    /// A paired device declined it (`pairing::Redemption::Declined`).
    Declined,
}

/// A device a redemption just paired.
#[derive(Debug)]
pub struct PairedDevice {
    pub device_id: String,
    pub renewal_token: Option<String>,
    pub credential: String,
    /// The device holds a pairing grant: its shell may enroll a first passkey
    /// with no OOB code (ADR 0883).
    pub approval_setup: bool,
}

/// The session approval key a pairing screen offers with its redemption.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ApprovalSetupKey {
    pub approval_key_id: String,
    pub public_key_spki: String,
}

struct GatewayInner {
    storage: lucidos_gateway_storage::storage_state::StorageState,
    disposable: Option<lucidos_home::disposable::Scope>,
    /// Per-state socket resolution for live tests, without changing HOME or
    /// the isolated socket root used by ordinary unit tests.
    #[cfg(test)]
    engine_address_factory: fn(&std::path::Path, u16) -> EngineAddress,
    /// Base dir for relative workspace dirs, `deleted/`, and `config/`.
    app_data: PathBuf,
    /// The packaged desktop service launched this gateway in its own data dir.
    has_desktop_client: bool,
    /// Stable per data directory; disclosed only on authenticated pairing routes.
    gateway_id: String,
    gateway_port: u16,
    /// The interfaces this gateway listens on, as resolved at boot.
    bind_choice: net_config::BindChoice,
    /// The machine-local token proving a caller is a process on this machine
    /// (`lucidos_gateway_base::auth`). Minted at startup, never logged.
    ///
    /// Sent on exactly one hop, the proxy's upstream request, so a wide-bound
    /// engine can tell the gateway from the network. See [`crate::proxy`].
    local_token: String,
    /// The hook socket token, minted beside [`Self::local_token`].
    ///
    /// Presented by the hook socket on its engine hop and by nothing else. It
    /// reaches one engine route, so a delivery from the open internet cannot
    /// become a workspace restart (`lucidos_local_token::HOOK_SOCKET_TOKEN_FILE`).
    hook_socket_token: String,
    /// The credential cookie this gateway writes and reads first
    /// (`auth::device_cookie_name`). Per gateway, because a cookie ignores the
    /// port, so one name would put two gateways in one slot on a hostname.
    device_cookie_name: String,
    /// Paired devices and users, projected from [`Self::event_log`]. Who
    /// may reach this gateway over the network is read from here.
    ///
    /// `authorize` takes this lock on EVERY request, so nothing may hold it
    /// across a file write. [`GatewayState::record`] holds it only to decide
    /// and to apply.
    directory: Mutex<lucidos_gateway_base::gateway_event_log::Directory>,
    pending_returns: Mutex<std::collections::HashSet<String>>,
    /// This gateway's own event log, under its data dir. Holding this lock
    /// serializes writers, so the file and the projection see one order.
    event_log: Mutex<lucidos_gateway_base::gateway_event_log::EventLog>,
    /// Device pairings minted and not yet redeemed. Never persisted: a pairing
    /// lives five minutes, so surviving a restart would buy nothing.
    pending_pairings: Mutex<pairing::PendingPairings>,
    /// The gateways this one has granted access to, and their pairing secrets
    /// (ADR 0590). Apart from the device store and its codes on purpose.
    paired_gateways: crate::gateway_protocol::PairedGatewayStore,
    /// The remote gateways this one has paired with, holding their credentials
    /// (ADR 0590).
    remote_gateways: crate::remote_gateways::RemoteGatewayStore,
    /// Invalidation pokes for cross-workspace badge streams.
    badge_events: crate::badge_events::BadgeEvents,
    /// The user's order for the workspace list.
    workspace_order: crate::workspace_order::WorkspaceOrderStore,
    /// The transport every outbound peer request uses, with pooled
    /// connections and one credential boundary (ADR 0591).
    peer_connection: crate::peer_connection::PeerConnection,
    /// Relayed requests in flight per route, for the slow-relay lines.
    relay_traffic: Arc<crate::relay_timing::RelayTraffic>,
    /// The open responses and sockets, each ended when its access is.
    live_connections: Arc<LiveConnections>,
    /// Owner-approval ephemeral keys, WebAuthn credentials, and OOB codes.
    approval_keys: Arc<crate::approval_keys::ApprovalKeyRegistry>,
    /// B's compatibility verdicts per relayed workspace, as A.
    relay_probes: crate::relay_probe_cache::RelayProbeCache,
    remote_navigations: crate::relay_navigation::Handovers,
    /// Keeps [`GatewayState::log_device_refusal`] to one line a minute. An
    /// unpaired browser is refused once per asset, so an ungated line would
    /// bury the one a reader came for.
    refusal_log: Mutex<auth::LogThrottle>,
    /// The gateway's managed certificate, served on non-loopback connections
    /// when no operator certificate is set (`lucidos_gateway_tls`).
    certs: Arc<lucidos_gateway_tls::CertStore>,
    /// The engine binary to spawn per workspace. Must be explicit
    /// (`LUCIDOS_ENGINE_BIN`): the gateway's own `current_exe` is the gateway,
    /// not the engine (ADR 0014 §1).
    engine_bin: PathBuf,
    /// The built frontend dir (`dist/`) the gateway serves the picker from, and
    /// passes to engines via the inherited env so they serve it too.
    static_dir: Option<PathBuf>,
    /// True under the packaged desktop runtime. Reported in
    /// `GET /~/api/v1/control/gateway/status` so the picker hides the dev-only
    /// self-reload control: a packaged binary swap goes through the app updater
    /// and a full service restart.
    packaged: bool,
    /// On-disk registry, source of truth. Mutated under a short lock (never held
    /// across an await / provisioning).
    registry: Mutex<Registry>,
    /// Runtime stacks, keyed by workspace id.
    stacks: AsyncMutex<HashMap<String, Arc<AsyncMutex<StackRuntime>>>>,
    device_unread_reads: Mutex<HashMap<DeviceUnreadReadKey, WeakShared<DeviceUnreadRead>>>,
    /// Workspace ids currently being lazily brought up (proxy-hit on a stopped
    /// workspace). Guards against a burst of concurrent requests each spawning a
    /// duplicate engine before the stack lands in `stacks`.
    starting: AsyncMutex<HashSet<String>>,
    /// When the gateway last stopped each workspace's engine, for the ids it has
    /// not installed a stack for since. Read by
    /// [`GatewayState::adopt_running_engines`], which must not re-adopt the
    /// engine a stop is still draining. Never persisted: a stop the gateway did
    /// not live to see through has no engine left to guard against.
    stopped_at: RwLock<HashMap<String, chrono::DateTime<chrono::Utc>>>,
    /// Hot-path id to engine address for the proxy, so proxying never contends
    /// with a stack mutex held during a multi-second respawn.
    routes: RwLock<HashMap<String, EngineAddress>>,
    /// id to its engine's client contract, as last probed in this engine
    /// boot. Cleared with the route, on every spawn and on a failed probe.
    engine_contracts: RwLock<HashMap<String, crate::remote_browser::ClientContract>>,
    /// id to the stamp key of the engine this gateway spawned there, for the
    /// proxy to sign each device it forwards. Absent for an engine it adopted
    /// without a key, which then reads every device as unattested.
    stamp_keys: RwLock<crate::stamp_handover::StampKeys>,
    /// id to current cold-boot phase, rendered as the boot-splash label
    /// ([`lucidos_gateway_base::boot_phase`]). Written by the gateway as it provisions and
    /// spawns, and by the `boot-phase` control endpoint when the engine reports.
    /// Entries are removed once the workspace is healthy or stopped, so a later
    /// cold open never shows a stale phase.
    boot_phases: RwLock<HashMap<String, BootProgress>>,
    /// id to why this workspace's boot attempt failed ([`lucidos_gateway_base::boot_failure`]).
    /// A TERMINAL entry means this boot cannot succeed: the splash renders the
    /// message with no refresh and the supervisor stops respawning. A RETRYING
    /// one is the splash label while the gateway works through its budget.
    ///
    /// Separate from `boot_phases` because `MarkUnhealthy` clears the phase on
    /// purpose, and that is exactly the moment the failure must survive. Cleared
    /// only when the workspace boots healthy, is stopped, or a fresh attempt
    /// begins.
    boot_failures: RwLock<HashMap<String, BootFailure>>,
    /// One active restore and the ordered unread terminal results.
    restore: RwLock<PickerRestore>,
    snapshot_restores: Mutex<HashSet<String>>,
    control_jobs: crate::control_jobs::ControlJobs,
    #[cfg(test)]
    snapshot_test: Mutex<Option<Arc<snapshot_restore::OrderingProbe>>>,
    operation_locks: lucidos_gateway_base::operation_lock::OperationLocks,
    /// Where the install inventory looks: the machine's roots, or a scratch
    /// home in a test state. `None` when `HOME` is unset.
    install_roots: Option<lucidos_installs::ScanRoots>,
    /// Configured bind addresses this process wants but does not hold yet (see
    /// [`net_config::bind_plan`]). Normally empty. Non-empty means the gateway
    /// is serving loopback while it waits for an interface to appear, a
    /// reachability degradation reported in `/~/api/v1/health`.
    pending_binds: RwLock<BTreeSet<SocketAddr>>,
    /// The public listener's port, set only once it has bound.
    public_port: std::sync::OnceLock<u16>,
    /// Path of the binary this process was launched from, used by the reload
    /// control to re-exec onto the rebuilt binary and to stat for the
    /// "new gateway available" check.
    exe_path: Option<PathBuf>,
    /// Cached gateway-binary check, re-run only when the binary's mtime moves,
    /// so the picker's 2s poll does not fork `current_exe --build-id` every tick.
    binary_check: Mutex<GatewayBinaryCheck>,
    /// The workspaces a scheduled `reload_gateway` hands to the new image, each
    /// with its [`Handover`], or `None` while no reload is scheduled (ADR 0461).
    scheduled_reload: Mutex<Option<ReloadRequest>>,
    restart_spans: Mutex<BTreeMap<String, GatewayRestartSpan>>,
    /// The workspaces the previous image handed to this one and this one has
    /// not restarted yet. A Stop takes its workspace out.
    handed_over: Mutex<BTreeSet<String>>,
    /// The machine's one release check: is a newer Lucidos PUBLISHED (ADR 0108)?
    /// A different question from `binary_check`, which asks whether a newer
    /// gateway binary sits on disk in a dev checkout.
    release_check: release_check::ReleaseCheck,
    /// The machine's one slowness watch (ADRs 0274, 0283).
    slowness: slowness::Slowness,
    /// The update relay to the desktop client (ADR 0338).
    update_relay: lucidos_gateway_releases::update_relay::UpdateRelay,
    /// Staged restore uploads (ADR 0810).
    restore_uploads: crate::restore_upload::RestoreUploads,
}

/// Where a running engine's pid comes from, for the slowness attribution.
enum RunningEngine {
    Child(u32),
    Adopted(PathBuf),
}

/// Memoized "is a newer gateway binary on disk?" verdict, keyed by the binary's
/// last-seen mtime. A `None` mtime means not yet checked.
#[derive(Default)]
struct GatewayBinaryCheck {
    last_mtime: Option<std::time::SystemTime>,
    disk_id: Option<String>,
    update_available: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ObservedGatewayBinary {
    mtime: std::time::SystemTime,
    build_id: String,
}

impl GatewayBinaryCheck {
    fn observed_binary(&self) -> Option<ObservedGatewayBinary> {
        Some(ObservedGatewayBinary {
            mtime: self.last_mtime?,
            build_id: self.disk_id.clone()?,
        })
    }

    fn after_exec(observed: Option<ObservedGatewayBinary>, exe: Option<&Path>) -> Self {
        let Some(observed) = observed else {
            return Self::default();
        };
        if observed.build_id != GATEWAY_BUILD_ID
            || exe.and_then(gateway_binary_mtime) != Some(observed.mtime)
        {
            return Self::default();
        }
        Self {
            last_mtime: Some(observed.mtime),
            disk_id: Some(observed.build_id),
            update_available: false,
        }
    }
}

fn gateway_binary_mtime(exe: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(exe).and_then(|m| m.modified()).ok()
}

impl GatewayState {
    /// A state with an empty registry and nothing running, for a test that
    /// needs to drive a `Router` rather than a live gateway.
    ///
    /// Every path here is under the OS temp dir and nothing is written unless a
    /// test asks for it, so this touches no real workspace.
    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self::for_tests_with_static_dir(None)
    }

    /// [`Self::for_tests`], with a frontend dir, for a test that needs a real
    /// shell served rather than "no frontend configured".
    ///
    /// A supplied directory also roots the fixture's gateway state and workspaces.
    #[cfg(test)]
    pub fn for_tests_with_static_dir(static_dir: Option<PathBuf>) -> Self {
        Self::for_tests_with(static_dir, "test-local-token")
    }

    /// [`Self::for_tests_with_static_dir`], plus what a test running against a
    /// REAL engine has to match: the machine-local token that engine derived
    /// its frame-capability key from.
    #[cfg(test)]
    pub fn for_tests_with(static_dir: Option<PathBuf>, local_token: &str) -> Self {
        static SHARED_SCRATCH: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let fixture = static_dir.clone().unwrap_or_else(|| {
            tempfile::tempdir_in(SHARED_SCRATCH.get_or_init(|| tempfile::tempdir().unwrap()))
                .unwrap()
                .keep()
        });
        let scratch = fixture.join("state");
        let snapshot_home = scratch.join("snapshot-home");
        let badge_events = crate::badge_events::BadgeEvents::new();
        let remote_gateways = crate::remote_gateways::RemoteGatewayStore::load(
            lucidos_gateway_base::auth::remote_gateways_path(&scratch),
        )
        .unwrap();
        remote_gateways.attach_badge_events(badge_events.clone());
        let storage = lucidos_gateway_storage::storage_state::StorageState::new(
            PgBackend::unreachable_for_tests(),
            scratch.join("workspaces.json"),
            lucidos_home::workspaces_dir_in(&fixture),
            snapshot_home,
            None,
        );
        *storage.relocation_query.lock().unwrap() = Some(Arc::new(|_, _| Ok("[]".into())));
        GatewayState {
            inner: Arc::new(GatewayInner {
                storage,
                #[cfg(test)]
                engine_address_factory: EngineAddress::for_workspace,
                gateway_id: lucidos_gateway_base::gateway_identity::load_or_create(&scratch)
                    .unwrap(),
                app_data: scratch.clone(),
                has_desktop_client: false,
                gateway_port: 5251,
                bind_choice: net_config::BindChoice::Loopback,
                local_token: local_token.to_string(),
                hook_socket_token: "test-hook-socket-token".to_string(),
                device_cookie_name: auth::device_cookie_name(&scratch),
                directory: Mutex::new(lucidos_gateway_base::gateway_event_log::Directory::default()),
                pending_returns: Mutex::default(),
                event_log: Mutex::new(
                    lucidos_gateway_base::gateway_event_log::open(&scratch, None)
                        .expect("a scratch dir opens an empty log")
                        .0,
                ),
                pending_pairings: Mutex::new(pairing::PendingPairings::new(
                    pairing::PairingKind::Device,
                )),
                paired_gateways: crate::gateway_protocol::PairedGatewayStore::load(
                    crate::gateway_protocol::paired_gateways_path(&scratch),
                )
                .unwrap(),
                remote_gateways,
                badge_events,
                workspace_order: crate::workspace_order::WorkspaceOrderStore::load(
                    crate::workspace_order::workspace_order_path(&scratch),
                ),
                peer_connection: crate::peer_connection::PeerConnection::new().unwrap(),
                relay_traffic: Arc::default(),
                live_connections: Arc::default(),
                approval_keys: Arc::default(),
                relay_probes: Default::default(),
                remote_navigations: Default::default(),
                refusal_log: Mutex::new(auth::LogThrottle::default()),
                certs: Arc::default(),
                engine_bin: scratch.join("lucidos-engine"),
                static_dir,
                packaged: false,
                registry: Mutex::new(Registry::default()),
                disposable: None,
                stacks: AsyncMutex::new(HashMap::new()),
                device_unread_reads: Mutex::default(),
                starting: AsyncMutex::new(HashSet::new()),
                stopped_at: RwLock::new(HashMap::new()),
                routes: RwLock::new(HashMap::new()),
                engine_contracts: RwLock::default(),
                stamp_keys: RwLock::new(HashMap::new()),
                boot_phases: RwLock::new(HashMap::new()),
                boot_failures: RwLock::new(HashMap::new()),
                restore: RwLock::new(PickerRestore::load(&scratch).unwrap()),
                snapshot_restores: Mutex::new(HashSet::new()),
                control_jobs: Default::default(),
                #[cfg(test)]
                snapshot_test: Mutex::new(None),
                operation_locks: Default::default(),
                install_roots: Some(lucidos_installs::ScanRoots::under(
                    &scratch.join("install-home"),
                )),
                pending_binds: RwLock::new(BTreeSet::new()),
                public_port: std::sync::OnceLock::new(),
                exe_path: None,
                binary_check: Mutex::new(GatewayBinaryCheck::default()),
                scheduled_reload: Mutex::new(None),
                restart_spans: Mutex::new(BTreeMap::new()),
                handed_over: Mutex::new(BTreeSet::new()),
                // Not packaged and no executable path, so the gate is shut and
                // no test can reach the network through this.
                release_check: release_check::ReleaseCheck::new(&release_check::Deployment {
                    packaged: false,
                    exe: None,
                    app_data: scratch.clone(),
                    default_prefix: None,
                    units: Vec::new(),
                    config_path: Some(scratch.join("updates.toml")),
                }),
                slowness: slowness::Slowness::default(),
                update_relay: lucidos_gateway_releases::update_relay::UpdateRelay::default(),
                restore_uploads: crate::restore_upload::RestoreUploads::new(
                    crate::restore_upload::restore_uploads_path(&scratch),
                ),
            }),
        }
    }

    pub(crate) fn storage(&self) -> &lucidos_gateway_storage::storage_state::StorageState {
        &self.inner.storage
    }

    #[cfg(test)]
    pub(crate) fn storage_mut(
        &mut self,
    ) -> &mut lucidos_gateway_storage::storage_state::StorageState {
        &mut Arc::get_mut(&mut self.inner)
            .expect("only an unshared test state is reconfigured")
            .storage
    }

    pub(crate) fn registry_mutex(&self) -> &Mutex<Registry> {
        &self.inner.registry
    }

    pub(crate) fn app_data(&self) -> &PathBuf {
        &self.inner.app_data
    }

    /// The one engine binary every workspace this gateway starts runs.
    pub(crate) fn engine_bin(&self) -> &Path {
        &self.inner.engine_bin
    }

    /// Every registered workspace, in registry order.
    pub(crate) fn registered_workspaces(&self) -> Vec<Workspace> {
        self.inner.registry.lock().unwrap().workspaces.clone()
    }

    /// The engine address of every workspace with a running stack. Reads no
    /// stack lock, since a respawn holds one for a whole engine boot.
    pub(crate) async fn running_engine_addresses(&self) -> HashMap<String, EngineAddress> {
        let running: HashSet<String> = self.inner.stacks.lock().await.keys().cloned().collect();
        self.registered_workspaces()
            .into_iter()
            .filter(|ws| running.contains(&ws.id))
            .map(|ws| {
                let address = self.engine_address_of(&ws);
                (ws.id, address)
            })
            .collect()
    }

    fn is_runtime_deliverable(&self, id: &str) -> bool {
        self.engine_address(id).is_some()
            && self.stamp_key(id).is_some()
            && self.boot_failure(id).is_none()
            && !self.snapshot_restore_blocks(id)
    }

    /// Local workspaces whose engine route is healthy, stamp-verified, and
    /// ready to receive deliveries without waiting indefinitely on another
    /// workspace's lifecycle lock.
    pub(crate) async fn delivery_ready_workspaces(&self) -> HashSet<String> {
        const STACK_READINESS_LOCK_TIMEOUT: Duration = Duration::from_millis(100);
        let stacks: HashMap<String, Arc<AsyncMutex<StackRuntime>>> =
            self.inner.stacks.lock().await.clone();
        let candidates: Vec<(String, Option<Arc<AsyncMutex<StackRuntime>>>)> = self
            .registered_workspaces()
            .into_iter()
            .filter(|ws| self.is_runtime_deliverable(&ws.id))
            .map(|ws| {
                let stack = stacks.get(&ws.id).cloned();
                (ws.id, stack)
            })
            .collect();
        let healthy: Vec<(String, Option<Arc<AsyncMutex<StackRuntime>>>)> =
            futures::future::join_all(candidates.into_iter().map(|(id, stack)| async move {
                match stack {
                    None => Some((id, None)),
                    Some(stack) => {
                        let is_healthy = matches!(
                            tokio::time::timeout(STACK_READINESS_LOCK_TIMEOUT, stack.lock()).await,
                            Ok(guard) if guard.status().health == Health::Healthy
                        );
                        is_healthy.then_some((id, Some(stack)))
                    }
                }
            }))
            .await
            .into_iter()
            .flatten()
            .collect();
        if healthy.is_empty() {
            return HashSet::new();
        }
        let current_stacks = self.inner.stacks.lock().await;
        let still_attached: Vec<String> = healthy
            .into_iter()
            .filter(|(id, stack)| match stack {
                Some(checked) => current_stacks
                    .get(id)
                    .is_some_and(|current| Arc::ptr_eq(current, checked)),
                None => !current_stacks.contains_key(id),
            })
            .map(|(id, _)| id)
            .collect();
        drop(current_stacks);
        still_attached
            .into_iter()
            .filter(|id| self.is_runtime_deliverable(id))
            .collect()
    }

    pub(crate) async fn announce_restart_intent(
        &self,
        devices: &BTreeMap<String, String>,
    ) -> usize {
        fn device_id(value: &str) -> Option<&str> {
            let id = value.trim();
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic())).then_some(id)
        }

        if devices.is_empty() {
            return 0;
        }
        let fallback = self.inner.directory.lock().ok().and_then(|directory| {
            devices
                .values()
                .map(String::as_str)
                .filter_map(device_id)
                .find(|id| {
                    directory
                        .devices
                        .devices
                        .iter()
                        .any(|device| device.id == *id)
                })
        });
        let running = self.running_engine_addresses().await;
        let targets = running.into_iter().filter_map(|(slug, engine)| {
            let id = devices
                .get(&slug)
                .map(String::as_str)
                .and_then(device_id)
                .or(fallback)?;
            let key = self.stamp_key(&slug)?;
            Some(async move {
                stack::notify_restart_intent(&engine, Some((&slug, &key)), Some(id)).await
            })
        });
        futures::future::join_all(targets)
            .await
            .into_iter()
            .filter(|outcome| *outcome == stack::RestartIntentNotify::Delivered)
            .count()
    }

    pub(crate) fn restore_uploads(&self) -> &crate::restore_upload::RestoreUploads {
        &self.inner.restore_uploads
    }

    pub(crate) fn has_desktop_client(&self) -> bool {
        self.inner.has_desktop_client
    }

    #[cfg(test)]
    pub(crate) fn with_desktop_client_for_tests(mut self) -> Self {
        Arc::get_mut(&mut self.inner).unwrap().has_desktop_client = true;
        self
    }

    async fn record_workspace_navigation(&self, id: &str) -> Result<(), BoxError> {
        let Some(_operation) = self.try_workspace_operation(id) else {
            return Ok(());
        };
        if self.snapshot_restore_blocks(id) {
            return Ok(());
        }
        self.record_workspace_open(id, chrono::Utc::now())
    }

    fn record_workspace_open(
        &self,
        id: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), BoxError> {
        let mut registry = self.inner.registry.lock().unwrap();
        let Some(workspace) = registry.get(id) else {
            return Ok(());
        };
        // Boot splashes reload frequently; preserve activity without writing on
        // every reload. The durable registry remains authoritative on failure.
        if workspace
            .cleanup
            .last_opened_at
            .is_some_and(|at| now.signed_duration_since(at).num_seconds() < 60)
        {
            return Ok(());
        }
        let mut updated = registry.clone();
        let workspace = updated
            .workspaces
            .iter_mut()
            .find(|ws| ws.id == id)
            .ok_or("workspace disappeared")?;
        workspace.cleanup.last_opened_at = Some(now);
        updated.save(&self.inner.storage.registry_path)?;
        *registry = updated;
        Ok(())
    }

    pub(crate) async fn list_trash(
        &self,
    ) -> Result<Vec<lucidos_gateway_storage::trash::Listing>, ApiError> {
        let app_data = self.app_data().to_owned();
        tokio::task::spawn_blocking(move || lucidos_gateway_storage::trash::list(&app_data))
            .await
            .map_err(|_| ApiError::conflict("Trash listing failed"))?
            .map_err(|e| ApiError::conflict(e.to_string()))
    }

    /// Restore only server-owned journal paths, under the same workspace lock
    /// as deletion/provisioning. Dumps remain retained for explicit Empty Trash.
    pub(crate) async fn restore_trash(&self, id: &str) -> Result<(), ApiError> {
        let _review = self.cleanup_review_mutation();
        if id.starts_with("database-") {
            return self.restore_database_trash(id).await;
        }
        let backend = self.inner.storage.pg_backend.clone();
        let app_data = self.app_data().to_owned();
        self.restore_trash_with(id, move |entry, dump| {
            let operation = &entry
                .recovery
                .as_ref()
                .ok_or("missing recovery identity")?
                .operation;
            let workspace_id = &entry
                .workspace
                .as_ref()
                .ok_or("not a registered workspace")?
                .id;
            postgres::cleanup_restore(
                &backend,
                &app_data,
                workspace_id,
                operation,
                dump,
                entry.deletion_operation.as_deref(),
            )?;
            // The folder came to Trash with a marker that can name another Docker.
            let root = dump.parent().ok_or("Trash dump has no folder")?;
            let folder = entry.recovery_location(root)?;
            postgres::record_database(&backend, &app_data, workspace_id, &folder)
        })
        .await
    }

    /// The workspace broker's Trash restore: a registered workspace whose
    /// journaled entry is machine-made, and nothing else.
    pub(crate) async fn restore_machine_made_trash(&self, id: &str) -> Result<(), ApiError> {
        let parent = self.app_data().join("deleted");
        let workspace = if id.starts_with("database-") {
            None
        } else {
            lucidos_gateway_storage::trash::Entry::load(&parent, id)
                .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?
                .0
                .workspace
        };
        let workspace = workspace.ok_or_else(|| {
            ApiError::forbidden("an agent may restore only a registered workspace from Trash")
                .unchanged()
        })?;
        refuse_unless_machine_made(&workspace, "restore").map_err(ApiError::unchanged)?;
        self.restore_trash(id).await
    }

    /// Set the origin of a workspace nobody has classified yet. The owner's
    /// batch confirm is the authority, so only an `unknown` entry moves.
    pub(crate) async fn classify_workspace(
        &self,
        id: &str,
        origin: registry::WorkspaceOrigin,
    ) -> Result<(), ApiError> {
        if origin == registry::WorkspaceOrigin::Unknown {
            return Err(ApiError::bad_request(
                "classify sets a known origin, never unknown",
            ));
        }
        let _review = self.cleanup_review_mutation();
        let _operation = self.workspace_operation(id).await;
        {
            let mut reg = self.inner.registry.lock().unwrap();
            let mut updated = reg.clone();
            let entry = updated
                .get_mut(id)
                .ok_or_else(|| ApiError::not_found("workspace not found"))?;
            if entry.cleanup.origin != registry::WorkspaceOrigin::Unknown {
                return Err(ApiError::conflict(format!(
                    "'{id}' is already classified; only an unknown workspace can be"
                )));
            }
            entry.cleanup.origin = origin;
            updated
                .save(&self.inner.storage.registry_path)
                .map_err(|e| ApiError::internal(e.to_string()))?;
            *reg = updated;
        }
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        if let Some(stack) = stack {
            stack.lock().await.ws.cleanup.origin = origin;
        }
        lucidos_gateway_base::log_legacy!("[Gateway] '{}' classified as {:?}", id, origin);
        Ok(())
    }

    async fn restore_trash_with(
        &self,
        id: &str,
        restore: impl FnOnce(&lucidos_gateway_storage::trash::Entry, &std::path::Path) -> Result<(), BoxError>
            + Send
            + 'static,
    ) -> Result<(), ApiError> {
        let peers = self
            .storage_peer_paths()
            .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?;
        self.restore_trash_with_peers(id, &peers, restore).await
    }

    async fn restore_trash_with_peers(
        &self,
        id: &str,
        peers: &[PathBuf],
        restore: impl FnOnce(&lucidos_gateway_storage::trash::Entry, &std::path::Path) -> Result<(), BoxError>
            + Send
            + 'static,
    ) -> Result<(), ApiError> {
        let failure = |e: BoxError| ApiError::conflict(e.to_string());
        let (entry, _) =
            lucidos_gateway_storage::trash::Entry::load(&self.app_data().join("deleted"), id)
                .map_err(|e| failure(e).unchanged())?;
        if entry.workspace.is_none() {
            return self.restore_folder_trash(id, &entry.original_dir).await;
        }
        let workspace = entry
            .workspace
            .clone()
            .ok_or_else(|| ApiError::conflict("missing registration").unchanged())?;
        let _operation = self.workspace_operation(&workspace.id).await;
        let _publication = self
            .resource_publication_lock()
            .map_err(ApiError::unchanged)?;
        if let Some(message) = workspace_relocation::blocked(self.app_data(), &workspace.id) {
            return Err(ApiError::conflict(message).unchanged());
        }
        lucidos_gateway_storage::workspace_storage::require_unreserved_archive_address(
            self.app_data(),
            &workspace.id,
            None,
        )
        .map_err(|e| failure(e).unchanged())?;
        let others = self
            .inner
            .registry
            .lock()
            .unwrap()
            .workspaces
            .iter()
            .filter(|other| other.id != workspace.id)
            .cloned()
            .collect::<Vec<_>>();
        let resources =
            lucidos_gateway_storage::cleanup::registered_resources(&others, self.app_data(), peers)
                .map_err(|e| failure(e).unchanged())?;
        resources
            .require_unowned_database(
                &postgres::database_name(&workspace.id).map_err(|e| failure(e).unchanged())?,
            )
            .map_err(|e| failure(e).unchanged())?;
        resources
            .require_unowned_destination(&entry.original_dir)
            .map_err(|e| failure(e).unchanged())?;
        let (mut entry, root) =
            lucidos_gateway_storage::trash::Entry::load(&self.app_data().join("deleted"), id)
                .map_err(|e| failure(e).unchanged())?;
        if entry.workspace.as_ref() != Some(&workspace)
            || workspace.resolve_dir(self.app_data()) != entry.original_dir
        {
            return Err(ApiError::conflict("Trash workspace identity changed").unchanged());
        }
        if entry.phase == lucidos_gateway_storage::trash::Phase::Prepared {
            // Before the move the database was never touched. Require the
            // original registration and inode; no dump, database restore or
            // provisioning is appropriate for canceling this preparation.
            if self.inner.registry.lock().unwrap().get(&workspace.id) != Some(&workspace) {
                return Err(
                    ApiError::conflict("prepared workspace registration changed").unchanged(),
                );
            }
            let workspace_id = workspace.id.clone();
            tokio::task::spawn_blocking(move || entry.cancel_prepared(&root))
                .await
                .map_err(|e| ApiError::conflict(e.to_string()))?
                .map_err(failure)?;
            self.clear_runtime_state(&workspace_id);
            self.clear_stop(&workspace_id);
            return Ok(());
        }
        if !matches!(
            entry.phase,
            lucidos_gateway_storage::trash::Phase::Completed
                | lucidos_gateway_storage::trash::Phase::Restoring
                | lucidos_gateway_storage::trash::Phase::DatabaseDropped
                | lucidos_gateway_storage::trash::Phase::Moved
        ) {
            return Err(ApiError::conflict("Trash entry is not awaiting recovery").unchanged());
        }
        let destination = self
            .storage()
            .trash_relocation(
                &self.storage_context(),
                &workspace,
                &entry,
                &root,
                &resources,
            )
            .map_err(|e| failure(e).unchanged())?;
        let mut restored = workspace.clone();
        if let Some(destination) = &destination {
            restored.dir = destination
                .target
                .to_str()
                .ok_or_else(|| ApiError::conflict("workspace directory is not UTF-8").unchanged())?
                .to_owned();
            restored.cleanup.provisioning = Some(destination.provisioning.clone());
        }
        if self
            .inner
            .registry
            .lock()
            .unwrap()
            .get(&workspace.id)
            .is_some_and(|existing| {
                entry.phase == lucidos_gateway_storage::trash::Phase::Completed
                    || (existing != &workspace && existing != &restored)
            })
        {
            return Err(ApiError::conflict("workspace is already registered").unchanged());
        }
        let snapshots = self
            .snapshot_root(&workspace.id)
            .map_err(|e| failure(e).unchanged())?;
        let dump = root.join("database.dump");
        let metadata = std::fs::symlink_metadata(&dump)
            .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?;
        if !metadata.is_file() {
            return Err(ApiError::conflict("Trash has no database recovery copy").unchanged());
        }
        let state = self.clone();
        let original = workspace.clone();
        let (mut entry, root, _owners, restored) =
            tokio::task::spawn_blocking(move || -> Result<_, BoxError> {
                let mut restored = restored;
                let owners = destination
                    .as_ref()
                    .map(|_| {
                        lucidos_gateway_storage::workspace_storage::lock_stopped_workspace(
                            &entry.recovery_location(&root)?,
                            &stack::ProcessEngines,
                        )
                    })
                    .transpose()?;
                entry.begin_recovery_at(&root, destination.clone())?;
                restore(&entry, &dump)?;
                // INVARIANT: once the folder has left Trash, the transcript
                // check has passed. Its sources may be gone, so never repeat it.
                let unmoved = root.join("workspace");
                let undecided = match &destination {
                    Some(destination) if entry.recovery_location(&root)? == unmoved => {
                        Some(destination)
                    }
                    _ => None,
                };
                if let Some(destination) = undecided {
                    let paths = workspace_native_resume::MovePaths {
                        recorded_source: &entry.original_dir,
                        source: &destination.source,
                        present: &unmoved,
                        target: &destination.target,
                    };
                    if let Err(error) = state
                        .storage()
                        .native_resume_bindings(state.app_data(), &original)
                        .and_then(|rows| workspace_native_resume::preserve(&rows, &paths))
                    {
                        entry.retain_original_recovery(&root)?;
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] restoring '{}' to its original path: {error}",
                            original.id
                        );
                        restored = original;
                    }
                }
                entry.recover_folder(&root)?;
                entry.recover_snapshots(&root, &snapshots)?;
                if let Some(destination) = entry.recovery_destination() {
                    destination
                        .provisioning
                        .write(&destination.target, &state.inner.gateway_id)?;
                }
                Ok((entry, root, owners, restored))
            })
            .await
            .map_err(|e| ApiError::conflict(e.to_string()))?
            .map_err(failure)?;
        {
            let mut registry = self.inner.registry.lock().unwrap();
            let mut updated = registry.clone();
            if let Some(existing) = updated.get_mut(&workspace.id) {
                if existing != &workspace && existing != &restored {
                    return Err(ApiError::conflict("workspace registration changed"));
                }
                *existing = restored;
            } else {
                updated.add(restored).map_err(failure)?;
            }
            updated
                .save(&self.inner.storage.registry_path)
                .map_err(failure)?;
            *registry = updated;
            std::fs::File::open(
                self.inner
                    .storage
                    .registry_path
                    .parent()
                    .expect("registry parent"),
            )
            .and_then(|file| file.sync_all())
            .map_err(|e| failure(e.into()))?;
        }
        entry.phase = lucidos_gateway_storage::trash::Phase::Restored;
        entry.save(&root).map_err(failure)?;
        self.clear_runtime_state(&workspace.id);
        self.clear_stop(&workspace.id);
        Ok(())
    }

    /// Run a long control mutation so a dropped request cannot cut it short
    /// ([`crate::control_jobs`]).
    pub(crate) async fn run_control_job<F>(
        &self,
        key: String,
        start: impl FnOnce() -> F,
    ) -> crate::control_jobs::JobOutcome
    where
        F: std::future::Future<Output = Result<crate::control_jobs::JobBody, ApiError>>
            + Send
            + 'static,
    {
        self.inner
            .control_jobs
            .run(key, crate::control_jobs::CONTROL_JOB_WAIT, start)
            .await
    }

    pub(crate) fn cleanup_review_mutation(&self) -> CleanupReviewMutation {
        let mut cache = self.inner.storage.cleanup_review.lock().unwrap();
        cache.mutations += 1;
        cache.invalidate();
        CleanupReviewMutation(self.clone())
    }

    /// Return the last scan immediately; expensive walks belong to a gateway job.
    pub fn cleanup_review(&self) -> lucidos_gateway_storage::cleanup::Review {
        let mut cache = self.inner.storage.cleanup_review.lock().unwrap();
        let stale = cache
            .report
            .scanned_at
            .is_none_or(|at| chrono::Utc::now().signed_duration_since(at).num_seconds() >= 60);
        if stale && !cache.running && cache.mutations == 0 {
            cache.running = true;
            let generation = cache.generation;
            let state = self.clone();
            tokio::spawn(async move {
                let own = state.inner.registry.lock().unwrap().workspaces.clone();
                let app_data = state.app_data().clone();
                let backend = state.inner.storage.pg_backend.clone();
                let peers = state
                    .peer_registries()
                    .and_then(|peers| peers.require_all());
                let result = tokio::task::spawn_blocking(move || {
                    let mut report =
                        lucidos_gateway_storage::cleanup::scan(own.clone(), &app_data, peers);
                    match postgres::cleanup_observations(&backend, &app_data) {
                        Ok(databases) => lucidos_gateway_storage::cleanup::merge_databases(
                            &mut report,
                            databases,
                        ),
                        Err(e) => report
                            .warnings
                            .push(format!("Database discovery unavailable: {e}")),
                    }
                    for row in &mut report.rows {
                        if let Some(ws) = row
                            .workspace
                            .as_ref()
                            .and_then(|w| own.iter().find(|ws| ws.id == w.id))
                        {
                            row.fingerprint =
                                lucidos_gateway_storage::cleanup::observed_workspace_fingerprint(
                                    ws,
                                    &row.directory,
                                    row.database.as_ref(),
                                    row.running,
                                    row.folder_bytes,
                                );
                        }
                    }
                    report
                })
                .await;
                let mut cache = state.inner.storage.cleanup_review.lock().unwrap();
                match result {
                    Ok(report) => cache.publish(generation, report),
                    Err(e) => cache
                        .report
                        .warnings
                        .push(format!("Cleanup scan failed: {e}")),
                }
                cache.running = false;
            });
        }
        let mut report = cache.report.clone();
        report.refreshing = cache.running || cache.mutations > 0;
        report
    }

    /// What this request proved about itself (`lucidos_gateway_base::auth`).
    ///
    /// A poisoned paired-device lock resolves to `Unauthorized`. Failing closed
    /// is right here: the alternative is admitting an unauthenticated caller
    /// because an unrelated thread panicked.
    pub fn authorize(
        &self,
        headers: &axum::http::HeaderMap,
        form: auth::CookieForm,
    ) -> auth::Authorization {
        self.authorize_with_match(headers, form).0
    }

    /// [`Self::authorize`] for a request whose acceptor tagged its connection.
    pub fn authorize_request<B>(&self, req: &axum::http::Request<B>) -> auth::Authorization {
        self.authorize(req.headers(), auth::CookieForm::of_request(req))
    }

    /// [`Self::authorize`], also handing back the cookie that resolved.
    ///
    /// `enforce` wants both halves off one scan of the `Cookie` header, because
    /// it runs on every proxied request and has to re-issue what it matched.
    pub fn authorize_with_match<'a>(
        &self,
        headers: &'a axum::http::HeaderMap,
        form: auth::CookieForm,
    ) -> (auth::Authorization, Option<auth::PresentedCredential<'a>>) {
        match self.inner.directory.lock() {
            Ok(directory) => auth::authorize_with_match(
                headers,
                &self.inner.local_token,
                &directory.devices,
                &self.inner.device_cookie_name,
                form,
            ),
            Err(_) => (auth::Authorization::Unauthorized, None),
        }
    }

    /// Say that a caller carrying cookies was turned away.
    ///
    /// The one question this answers is the one a refused user asks: the store
    /// lists my phone, so why the pairing screen? Names and counts only, never
    /// a credential, and at most one line a minute.
    ///
    /// Silence is [`auth::refusal_is_worth_logging`]'s call, and it turns on
    /// having no cookie AT ALL rather than no credential. Counting credentials
    /// alone made the split-jar bug silent: the reader saw none and read a
    /// paired phone as a browser that had never paired.
    pub fn log_device_refusal(&self, headers: &axum::http::HeaderMap, form: auth::CookieForm) {
        let audit =
            auth::presented_credential_summary(headers, &self.inner.device_cookie_name, form);
        if !auth::refusal_is_worth_logging(audit) {
            return;
        }
        let allowed = self
            .inner
            .refusal_log
            .lock()
            .map(|mut t| t.allow(std::time::Instant::now(), auth::REFUSAL_LOG_WINDOW))
            .unwrap_or(false);
        if !allowed {
            return;
        }
        lucidos_gateway_base::log_legacy!(
            "{}",
            auth::refusal_line(
                audit,
                &form.name(&self.inner.device_cookie_name),
                self.paired_devices().devices.len(),
            )
        );
    }

    pub fn gateway_id(&self) -> &str {
        &self.inner.gateway_id
    }

    /// The gateways this one has granted access to (ADR 0590).
    pub fn paired_gateways(&self) -> &crate::gateway_protocol::PairedGatewayStore {
        &self.inner.paired_gateways
    }

    /// The remote gateways this one has paired with (ADR 0590).
    pub fn remote_gateways(&self) -> &crate::remote_gateways::RemoteGatewayStore {
        &self.inner.remote_gateways
    }

    pub fn badge_events(&self) -> &crate::badge_events::BadgeEvents {
        &self.inner.badge_events
    }

    pub fn workspace_order(&self) -> &crate::workspace_order::WorkspaceOrderStore {
        &self.inner.workspace_order
    }

    /// Drop a deleted local workspace's key. A failure leaves a stale key,
    /// which the list ignores, so it is logged rather than failing the delete.
    pub(crate) fn forget_workspace_order(&self, id: &str) {
        if let Err(e) = self.inner.workspace_order.forget(id) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not drop {id} from the workspace order: {e}"
            );
        }
    }

    pub fn peer_connection(&self) -> &crate::peer_connection::PeerConnection {
        &self.inner.peer_connection
    }

    pub fn relay_traffic(&self) -> &Arc<crate::relay_timing::RelayTraffic> {
        &self.inner.relay_traffic
    }

    pub fn relay_probes(&self) -> &crate::relay_probe_cache::RelayProbeCache {
        &self.inner.relay_probes
    }

    pub(crate) fn remote_navigations(&self) -> &crate::relay_navigation::Handovers {
        &self.inner.remote_navigations
    }

    /// The credential cookie name this gateway writes (`auth::device_cookie_name`).
    pub fn device_cookie_name(&self) -> &str {
        &self.inner.device_cookie_name
    }

    /// The full-authority credential, for the proxy's upstream hop only.
    ///
    /// Never sent to a client, and never forwarded from one: the proxy strips
    /// the inbound header and re-injects this, exactly as it does for the
    /// device id (ADR 0050's reasoning, applied to a secret).
    pub fn local_token(&self) -> &str {
        &self.inner.local_token
    }

    /// The hook socket token, for the hook socket's engine hop only.
    pub fn hook_socket_token(&self) -> &str {
        &self.inner.hook_socket_token
    }

    /// The managed certificate store the non-loopback listeners serve from.
    pub fn certs(&self) -> &Arc<lucidos_gateway_tls::CertStore> {
        &self.inner.certs
    }

    /// A snapshot of the devices and users.
    pub fn directory(&self) -> lucidos_gateway_base::gateway_event_log::Directory {
        self.inner
            .directory
            .lock()
            .map(|d| d.clone())
            .unwrap_or_default()
    }

    /// An incoming gateway can reach a workspace before any relayed device
    /// appears in the directory.
    pub(crate) fn allows_client_diagnostics(&self) -> bool {
        self.inner
            .directory
            .lock()
            .is_ok_and(|d| d.users.len() <= 1 && d.relayed.is_empty())
            && self.paired_gateways().has_no_incoming_pairings()
    }

    /// A snapshot of the paired devices, for the management list.
    pub fn paired_devices(&self) -> auth::PairedDevices {
        self.directory().devices
    }

    /// Mint a one-time device pairing, carrying the name the minter suggested
    /// and the user the device will join.
    pub fn mint_pairing(
        &self,
        intent: pairing::PairingIntent,
    ) -> Result<pairing::MintedPairing, String> {
        self.inner
            .pending_pairings
            .lock()
            .map_err(|_| "pairing state is unavailable".to_string())?
            .mint(intent)
            .map_err(|e| format!("could not mint a pairing code: {e}"))
    }

    /// Redeem a secret or short code from `channel`, and enrol a device called
    /// `label`.
    ///
    /// A secret redemption of an attested device's mint grants approval setup,
    /// bound to `setup_key`. A short code or any other minter grants nothing.
    ///
    /// A refused attempt is a caller error rather than a failure, and each kind
    /// is reported apart so the handler can answer it plainly. The pairing is
    /// consumed before the credential is minted, so a failure to persist cannot
    /// leave it redeemable twice.
    pub fn redeem_pairing(
        &self,
        presented: &str,
        channel: pairing::PairingChannel,
        requested_label: Option<&str>,
        setup_key: Option<&ApprovalSetupKey>,
    ) -> Result<PairingOutcome, String> {
        // The name the device typed wins when it gave one, because that person
        // is being more specific than whoever minted the code. Otherwise the
        // `lucidos pair --label` name applies, and only then the fallback.
        let requested_label = requested_label.map(str::trim).filter(|s| !s.is_empty());
        let asking_as = requested_label.unwrap_or("Unnamed device");
        let gate = self.owner_gate(asking_as);
        let intent = {
            let mut pending = self
                .inner
                .pending_pairings
                .lock()
                .map_err(|_| "pairing state is unavailable".to_string())?;
            match pending.redeem(presented, channel, gate) {
                pairing::Redemption::Redeemed(intent) => intent,
                pairing::Redemption::Rejected => return Ok(PairingOutcome::Rejected),
                pairing::Redemption::LocalOnly => return Ok(PairingOutcome::LocalOnly),
                pairing::Redemption::Throttled => return Ok(PairingOutcome::Throttled),
                pairing::Redemption::AwaitingOwner { started } => {
                    if started {
                        crate::pairing_requests::signal_engines(
                            self,
                            Some((pairing::PairingKind::Device, asking_as)),
                        );
                    }
                    return Ok(PairingOutcome::AwaitingOwner);
                }
                pairing::Redemption::Declined => return Ok(PairingOutcome::Declined),
            }
        };
        let label = requested_label
            .map(str::to_string)
            .or(intent.label)
            .unwrap_or_else(|| "Paired device".to_string());
        let credential =
            auth::mint_credential().map_err(|e| format!("could not mint a credential: {e}"))?;
        let device_id = match &intent.renewal {
            Some(renewal) => renewal.device_id.clone(),
            None => {
                auth::mint_device_id().map_err(|e| format!("could not mint a device id: {e}"))?
            }
        };
        let renewal_token = (intent.minter == pairing::Minter::LocalProcess)
            .then(auth::mint_credential)
            .transpose()
            .map_err(|e| format!("could not mint a renewal token: {e}"))?;
        let renewal_id = intent
            .renewal
            .as_ref()
            .map(|renewal| renewal.device_id.as_str());
        let recorded = self.record_with_renewal(renewal_id, |directory| {
            let (label, user) = if let Some(renewal) = &intent.renewal {
                if renewal_token.is_none()
                    || directory.renewal_digests.get(&device_id) != Some(&renewal.digest)
                    || directory.tombstones.iter().any(|t| t.covers(&device_id))
                {
                    return Err("the pairing changed before renewal".into());
                }
                let device = directory
                    .devices
                    .devices
                    .iter()
                    .find(|d| d.id == device_id)
                    .ok_or("device no longer paired")?;
                let user = directory
                    .user_of_device(&device_id)
                    .ok_or("device has no user")?;
                (&device.label, Some(user))
            } else {
                (&label, intent.user_id.as_deref())
            };
            let mut events = directory.pair(&device_id, label, &auth::digest(&credential), user)?;
            if let Some(token) = &renewal_token {
                events.push(GatewayEvent::DesktopRenewalIssued {
                    device_id: device_id.clone(),
                    digest: auth::digest(token),
                });
            }
            // Seen now, not left empty: this device is reaching us right now,
            // and an empty last-seen on a device that just paired reads stale.
            events.push(GatewayEvent::DeviceSeen {
                device_id: device_id.clone(),
            });
            Ok(events)
        })?;
        if let Err(refusal) = recorded {
            lucidos_gateway_base::log_legacy!("[Gateway] refused a pairing: {refusal}");
            return Ok(PairingOutcome::Rejected);
        }
        if renewal_id.is_some() {
            self.inner.live_connections.abort_device(&device_id);
        }
        lucidos_gateway_base::log_legacy!("[Gateway] paired a device: {label}");
        let owner_proven = intent.minter == pairing::Minter::AttestedDevice
            && matches!(
                pairing::Presented::of(presented, pairing::PairingKind::Device),
                pairing::Presented::Secret(_)
            );
        let approval_setup = match setup_key.filter(|_| owner_proven) {
            Some(key) => match self.inner.approval_keys.grant_pairing_setup(
                &device_id,
                &key.approval_key_id,
                &key.public_key_spki,
                chrono::Utc::now().timestamp(),
            ) {
                Ok(()) => true,
                Err(refusal) => {
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] paired a device without approval setup: {refusal:?}"
                    );
                    false
                }
            },
            None => false,
        };
        Ok(PairingOutcome::Paired(PairedDevice {
            device_id,
            renewal_token,
            credential,
            approval_setup,
        }))
    }

    /// What a redemption asking as `asking_as` checks its minter against,
    /// counted now. A relayed person is not a paired device.
    pub fn owner_gate<'a>(&self, asking_as: &'a str) -> pairing::OwnerGate<'a> {
        if self.directory().devices.devices.is_empty() {
            pairing::OwnerGate::NoDevicePaired
        } else {
            pairing::OwnerGate::DevicePaired { asking_as }
        }
    }

    /// Every redemption waiting for a paired device's answer, devices first.
    pub fn pairing_requests(&self) -> Vec<(pairing::PairingKind, pairing::PairingRequest)> {
        let devices = self
            .inner
            .pending_pairings
            .lock()
            .map(|p| p.requests())
            .unwrap_or_default();
        let gateways = self.inner.paired_gateways.requests();
        devices
            .into_iter()
            .map(|r| (pairing::PairingKind::Device, r))
            .chain(
                gateways
                    .into_iter()
                    .map(|r| (pairing::PairingKind::Gateway, r)),
            )
            .collect()
    }

    /// Answer the waiting request `id`, of either kind. `false` when none has
    /// that id. The caller must be a paired device.
    pub fn answer_pairing_request(
        &self,
        id: &str,
        answer: pairing::PairingAnswer,
    ) -> Result<bool, String> {
        let device = self
            .inner
            .pending_pairings
            .lock()
            .map_err(|_| "pairing state is unavailable".to_string())?
            .answer(id, answer);
        Ok(device || self.inner.paired_gateways.answer(id, answer)?)
    }

    pub fn live_connections(&self) -> &Arc<LiveConnections> {
        &self.inner.live_connections
    }

    pub(crate) fn access_is_held(&self, access: &Access) -> bool {
        match access {
            Access::Device(id) => self.device_is_paired(id),
            Access::Pairing(id) => self.paired_gateways().contains(id),
            Access::Remote { name, pairing_id } => {
                self.remote_gateways().contains_pairing(name, pairing_id)
            }
        }
    }

    /// Serve the rest of `response` only while `access` is held.
    pub(crate) fn while_held(&self, access: Access, response: Response) -> Response {
        let still_held = || self.access_is_held(&access);
        self.live_connections()
            .hold(access.clone(), response, still_held)
    }

    pub fn approval_keys(&self) -> &Arc<crate::approval_keys::ApprovalKeyRegistry> {
        &self.inner.approval_keys
    }

    #[cfg(test)]
    pub(crate) fn with_approval_storage_for_test(mut self, path: PathBuf) -> Self {
        let epochs = self.directory().approval_epochs;
        Arc::get_mut(&mut self.inner).unwrap().approval_keys = Arc::new(
            crate::approval_keys::ApprovalKeyRegistry::with_storage(path, epochs),
        );
        self
    }

    pub fn device_is_paired(&self, id: &str) -> bool {
        self.inner
            .directory
            .lock()
            .is_ok_and(|directory| directory.devices.devices.iter().any(|d| d.id == id))
    }

    /// Forget a paired device. `false` when no device had that id.
    pub fn revoke_device(&self, id: &str) -> Result<bool, String> {
        let recorded = self.record(|directory| Ok(directory.revoke(id)))?;
        let removed = recorded.is_ok_and(|events| !events.is_empty());
        if removed {
            lucidos_gateway_base::log_legacy!("[Gateway] revoked a paired device");
        }
        Ok(removed)
    }

    pub fn revoke_if_stale(&self, id: &str) -> Result<Option<bool>, String> {
        let _returns = self
            .inner
            .pending_returns
            .lock()
            .map_err(|_| "device stamps unavailable")?;
        let outcome = self.record(|directory| {
            let Some(device) = directory.devices.devices.iter().find(|d| d.id == id) else {
                return Ok(vec![]);
            };
            if !auth::is_stale(
                device.last_seen_at.as_ref().unwrap_or(&device.paired_at),
                chrono::Utc::now(),
            ) {
                return Err("device-active".into());
            }
            Ok(directory.revoke(id))
        })?;
        Ok(outcome.ok().map(|events| !events.is_empty()))
    }

    /// Record that `id` reached us, if it is a day since the last time.
    ///
    /// `true` when it stamped, which is the caller's cue to refresh that
    /// device's cookie on the same beat. `false` covers both "seen recently"
    /// and "no such device", because neither is worth a write.
    ///
    /// # This runs on every authorized request
    ///
    /// Serialize stale revocation with returns. A due stamp reaches disk before
    /// the request continues, including a return just shy of the stale threshold.
    /// A failed stamp stays due even though memory shows activity.
    pub fn touch_device(&self, id: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
        let seen = LoggedEvent {
            at: now.to_rfc3339(),
            event: GatewayEvent::DeviceSeen {
                device_id: id.to_string(),
            },
        };
        let Ok(mut pending) = self.inner.pending_returns.lock() else {
            return false;
        };
        {
            let Ok(mut directory) = self.inner.directory.lock() else {
                return false;
            };
            let Some(device) = directory.devices.devices.iter().find(|d| d.id == id) else {
                return false;
            };
            if !pending.contains(id) && !auth::last_seen_is_due(device.last_seen_at.as_deref(), now)
            {
                return false;
            }
            directory.apply(&seen);
        }
        let result = self
            .inner
            .event_log
            .lock()
            .map_err(|_| "the gateway event log is unavailable".to_string())
            .and_then(|log| log.append(&[seen]).map_err(|e| e.to_string()));
        if let Err(e) = result {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not record a device's last-seen time: {e}"
            );
            pending.insert(id.to_owned());
        } else {
            pending.remove(id);
        }
        drop(pending);
        crate::users_api::signal_engines(self);
        true
    }

    /// Decide on the current directory, append what was decided, then apply
    /// it. The outer error is a failure to write; the inner one is the
    /// decision's refusal, which is the caller's mistake.
    ///
    /// Hold the log lock throughout to serialize decisions. Acquire the directory
    /// lock again before appending, so a committed event can always be applied.
    pub fn record(
        &self,
        decide: impl FnOnce(
            &lucidos_gateway_base::gateway_event_log::Directory,
        ) -> Result<
            Vec<GatewayEvent>,
            lucidos_gateway_base::gateway_event_log::Refusal,
        >,
    ) -> Result<Result<Vec<LoggedEvent>, lucidos_gateway_base::gateway_event_log::Refusal>, String>
    {
        self.record_with_renewal(None, decide)
    }

    fn record_with_renewal(
        &self,
        renewal_id: Option<&str>,
        decide: impl FnOnce(
            &lucidos_gateway_base::gateway_event_log::Directory,
        ) -> Result<
            Vec<GatewayEvent>,
            lucidos_gateway_base::gateway_event_log::Refusal,
        >,
    ) -> Result<Result<Vec<LoggedEvent>, lucidos_gateway_base::gateway_event_log::Refusal>, String>
    {
        let log = self
            .inner
            .event_log
            .lock()
            .map_err(|_| "the gateway event log is unavailable".to_string())?;
        let decided = {
            let directory = self
                .inner
                .directory
                .lock()
                .map_err(|_| "the gateway directory is unavailable".to_string())?;
            decide(&directory)
        };
        let events = match decided {
            Ok(events) => events,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let logged: Vec<LoggedEvent> = events.into_iter().map(LoggedEvent::now).collect();
        let commit = || self.append_and_apply(&log, &logged);
        if let Some(id) = renewal_id {
            self.inner.approval_keys.renew_pairing(id, || {
                let directory = commit()?;
                Ok(directory.approval_epochs[id])
            })?;
        } else {
            drop(commit()?);
        }
        drop(log);
        for event in &logged {
            match &event.event {
                GatewayEvent::DeviceRevoked { device_id } => {
                    self.inner.live_connections.abort_device(device_id);
                    self.inner.approval_keys.revoke_device(device_id);
                    self.inner.remote_gateways.wake_revocations();
                }
                GatewayEvent::DeviceNamed { .. } => {
                    self.inner.approval_keys.notify_pending_oob_changed()
                }
                _ => {}
            }
        }
        if !logged.is_empty() {
            crate::users_api::signal_engines(self);
        }
        Ok(Ok(logged))
    }

    fn append_and_apply(
        &self,
        log: &lucidos_gateway_base::gateway_event_log::EventLog,
        logged: &[LoggedEvent],
    ) -> Result<std::sync::MutexGuard<'_, lucidos_gateway_base::gateway_event_log::Directory>, String>
    {
        let mut directory = self
            .inner
            .directory
            .lock()
            .map_err(|_| "the gateway directory is unavailable".to_string())?;
        log.append(logged)
            .map_err(|e| format!("could not write the gateway event log: {e}"))?;
        for event in logged {
            directory.apply(event);
        }
        Ok(directory)
    }

    #[cfg(test)]
    pub fn log_path_for_test(&self) -> PathBuf {
        self.inner.event_log.lock().unwrap().path().to_path_buf()
    }

    /// The directory a restart would rebuild from the log.
    #[cfg(test)]
    pub fn replayed_for_test(&self) -> lucidos_gateway_base::gateway_event_log::Directory {
        let path = self.log_path_for_test();
        lucidos_gateway_base::gateway_event_log::open(path.parent().unwrap(), None)
            .unwrap()
            .1
    }

    /// Pair `device` as it stands, timestamps included, under the first
    /// user, for a test that needs a seeded gateway.
    #[cfg(test)]
    pub fn seed_device_for_test(&self, device: auth::PairedDevice) -> Result<(), String> {
        let log = self.inner.event_log.lock().unwrap();
        let directory = self.directory();
        let mut logged = Vec::new();
        let user_id = match directory.first_user() {
            Some(first) => first.id.clone(),
            None => {
                let id = format!("op-{}", device.id);
                logged.push(LoggedEvent {
                    at: device.paired_at.clone(),
                    event: GatewayEvent::UserAdded {
                        user_id: id.clone(),
                        name: lucidos_gateway_base::gateway_event_log::FIRST_USER_NAME.to_string(),
                    },
                });
                id
            }
        };
        logged.push(LoggedEvent {
            at: device.paired_at.clone(),
            event: GatewayEvent::DevicePaired {
                device_id: device.id.clone(),
                label: device.label.clone(),
                credential_digest: device.credential_digest.clone(),
                user_id,
            },
        });
        if let Some(seen) = &device.last_seen_at {
            logged.push(LoggedEvent {
                at: seen.clone(),
                event: GatewayEvent::DeviceSeen {
                    device_id: device.id.clone(),
                },
            });
        }
        self.append_and_apply(&log, &logged).map(drop)
    }

    /// The engine serving `id`, if routed. Hot path, so no async locks.
    fn route(&self, id: &str) -> Option<EngineAddress> {
        self.inner.routes.read().ok()?.get(id).cloned()
    }

    /// Every routed engine, the ones the proxy would reach now.
    pub fn routed_engines(&self) -> Vec<EngineAddress> {
        self.inner
            .routes
            .read()
            .map(|r| r.values().cloned().collect())
            .unwrap_or_default()
    }

    /// The engine serving workspace `slug`, if one is running. `None` covers
    /// both an unregistered slug and a stopped workspace, which the hook socket
    /// deliberately answers alike.
    pub fn engine_address(&self, slug: &str) -> Option<EngineAddress> {
        self.route(slug)
    }

    /// The engine socket a registry entry's engine binds.
    fn engine_address_of(&self, ws: &Workspace) -> EngineAddress {
        #[cfg(test)]
        let address = self.inner.engine_address_factory;
        #[cfg(not(test))]
        let address = EngineAddress::for_workspace;
        address(&ws.resolve_dir(self.app_data()), ws.port)
    }

    #[cfg(test)]
    pub(crate) fn with_live_engine_sockets(mut self) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("configure socket resolution before sharing test state")
            .engine_address_factory = |workspace, port| {
            EngineAddress::at(
                lucidos_engine_socket::path_for(workspace).expect("live engine socket path"),
                port,
            )
        };
        self
    }

    #[cfg(test)]
    pub(crate) fn packaged_for_tests(mut self) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("configure packaging before sharing test state")
            .packaged = true;
        self
    }

    #[cfg(test)]
    pub(crate) async fn adopt_running_engines_for_test(&self) {
        self.adopt_running_engines().await;
    }

    /// The port this gateway is configured for.
    ///
    /// Read by the peer lookup, which must never hand back an install
    /// configured for it: under port contention only one of them binds it.
    pub fn gateway_port(&self) -> u16 {
        self.inner.gateway_port
    }

    /// The interfaces this gateway listens on, as resolved at boot.
    pub fn bind_choice(&self) -> net_config::BindChoice {
        self.inner.bind_choice
    }

    /// The port the public listener holds, or `None` when it is off or failed
    /// to bind.
    pub fn public_port(&self) -> Option<u16> {
        self.inner.public_port.get().copied()
    }

    /// The scheme a spawned engine serves on its TCP port, for the ports file
    /// and the spawn. Every engine binds loopback and serves plain http
    /// (ADR 0826). The gateway's own hop is the engine socket and has no scheme.
    pub fn engine_scheme(&self) -> &'static str {
        net_config::SCHEME_HTTP
    }

    /// Tell ONE stack's engine that a person asked for the teardown it is about
    /// to be signalled for, over that stack's own engine socket.
    ///
    /// Called from the two control-plane entry points, never from
    /// [`Self::respawn_stack`], which is also the supervisor's health-respawn
    /// path. An engine the supervisor culls was not stopped by anyone.
    /// Attributing it to a device would auto-resume work after a crash, which
    /// cause-gated resume exists to prevent.
    async fn notify_restart_intent(
        &self,
        s: &StackRuntime,
        requested_by: Option<&str>,
    ) -> stack::RestartIntentNotify {
        let key = self.stamp_key(&s.ws.id);
        let signer = key.as_deref().map(|key| (s.ws.id.as_str(), key));
        stack::notify_restart_intent(&s.engine_address(), signer, requested_by).await
    }

    /// Every engine stamp key this gateway holds, for a reload to hand over.
    fn stamp_keys_snapshot(&self) -> crate::stamp_handover::StampKeys {
        self.inner
            .stamp_keys
            .read()
            .map(|keys| keys.clone())
            .unwrap_or_default()
    }

    /// The stamp key of the engine this gateway spawned for `id`.
    pub(crate) fn stamp_key(&self, id: &str) -> Option<Arc<StampKey>> {
        self.inner.stamp_keys.read().ok()?.get(id).cloned()
    }

    /// Validate and optionally mint under the workspace operation lock.
    /// Directory failures refuse: an unknown device must never impersonate an owner.
    pub(crate) async fn grant_device_session(
        &self,
        id: &str,
        device_id: &str,
        ttl_secs: u64,
        check_only: bool,
        source: &str,
        require_creator: bool,
    ) -> Result<(Option<(String, u64)>, bool), ApiError> {
        let _operation = self.workspace_operation(id).await;
        let durable_eligible = {
            let registry =
                self.inner.registry.lock().map_err(|_| {
                    ApiError::internal("workspace registry unavailable").unchanged()
                })?;
            let ws = registry
                .get(id)
                .ok_or_else(|| ApiError::not_found("workspace not found").unchanged())?;
            refuse_unless_machine_made(ws, "grant a device session for")
                .map_err(ApiError::unchanged)?;
            ws.cleanup
                .created_by
                .as_ref()
                .is_some_and(|creator| creator.workspace_id == source)
        };
        if require_creator && !durable_eligible {
            return Err(ApiError::forbidden(
                "workspace creator no longer matches the device-session permission",
            )
            .unchanged());
        }
        let validate = || {
            if !lucidos_gateway_stamp::is_valid_session_device_id(device_id) {
                return Err(ApiError::bad_request("invalid device id"));
            }
            if ttl_secs == 0 || ttl_secs > lucidos_gateway_stamp::MAX_SESSION_SECS {
                return Err(ApiError::bad_request(
                    "device session lifetime must be between 1 second and 4 hours",
                ));
            }
            self.stamp_key(id)
                .ok_or_else(|| ApiError::conflict("the workspace has no gateway stamp key"))
        };
        let key = validate().map_err(ApiError::unchanged)?;
        // Keep the directory lock through signing, so pairing cannot race the check.
        let directory =
            self.inner.directory.lock().map_err(|_| {
                ApiError::internal("the device directory is unavailable").unchanged()
            })?;
        // Relay identities use `pairing:device` (relay::namespaced_device_id).
        // Reserve that namespace even before a remote device first arrives.
        if device_id.contains(':') || directory.devices.devices.iter().any(|d| d.id == device_id) {
            return Err(ApiError::conflict(
                "a device session cannot name a paired device or use the relay namespace",
            )
            .with_reason(lucidos_gateway_constants::DEVICE_SESSION_OWNER_DEVICE)
            .unchanged());
        }
        if check_only {
            return Ok((None, durable_eligible));
        }
        let now = lucidos_gateway_stamp::now_unix();
        let session = key
            .sign_session(id, device_id, now, ttl_secs)
            .ok_or_else(|| ApiError::bad_request("invalid device session").unchanged())?;
        Ok((Some((session, now + ttl_secs)), durable_eligible))
    }

    #[cfg(test)]
    pub(crate) fn poison_directory_for_test(&self) {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _directory = self.inner.directory.lock().unwrap();
            panic!("fixture directory failure");
        }))
        .is_err());
    }

    /// Give `id` a stamp key, as a spawn would.
    #[cfg(test)]
    pub(crate) fn set_stamp_key_for_test(&self, id: &str, key: StampKey) {
        if let Ok(mut keys) = self.inner.stamp_keys.write() {
            keys.insert(id.to_string(), Arc::new(key));
        }
    }

    pub(crate) async fn has_stack(&self, id: &str) -> bool {
        self.inner.stacks.lock().await.contains_key(id)
    }

    #[cfg(test)]
    pub(crate) async fn stack_for_test(&self, id: &str) -> Arc<AsyncMutex<StackRuntime>> {
        self.inner.stacks.lock().await[id].clone()
    }

    #[cfg(test)]
    pub(crate) async fn detach_stopped_stack_for_test(&self, id: &str) {
        self.inner.stacks.lock().await.remove(id);
        self.clear_runtime_state(id);
    }

    #[cfg(test)]
    pub(crate) async fn install_notification_stack_for_test(&self, dir: &Path) {
        self.install_notification_stack_named_for_test("dev", dir)
            .await;
    }

    #[cfg(test)]
    pub(crate) async fn install_notification_stack_named_for_test(&self, id: &str, dir: &Path) {
        let ws = Workspace {
            id: id.into(),
            name: id.into(),
            dir: dir.to_string_lossy().into_owned(),
            port: 5199,
            database_url: None,
            cleanup: Default::default(),
            autostart: false,
        };
        // Remote listing fixtures may have already registered this workspace.
        if self.inner.registry.lock().unwrap().get(id).is_none() {
            self.register_for_test(ws.clone());
        }
        self.install_stack(
            id,
            StackRuntime {
                ws,
                resolved_dir: dir.to_path_buf(),
                pg: PgHandle::External,
                engine: None,
                keeper: EngineKeeper::External,
                health: Health::Healthy,
                restart_attempts: 0,
                health_misses: 0,
                last_spawn: None,
                last_error: None,
                last_unread: Some(12),
                last_successful_backup: None,
                row_subscription: crate::row_subscription::RowSubscription::live_for_test(),
            },
        )
        .await;
    }

    #[cfg(test)]
    pub async fn forget_device_unread_for_test(&self, id: &str) {
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        if let Some(stack) = stack {
            stack.lock().await.row_subscription.forget_devices();
        }
    }

    /// The id of the workspace a cross-workspace call names as `name`.
    ///
    /// A caller knows its target by directory name, which is the id for a
    /// gateway-provisioned workspace and may differ for one registered by path.
    /// So the id wins, then the one workspace whose directory carries the name.
    pub(crate) fn workspace_call_target(&self, name: &str) -> Option<String> {
        self.workspace_call_target_record(name).map(|ws| ws.id)
    }

    pub(crate) fn workspace_call_target_record(&self, name: &str) -> Option<Workspace> {
        let registry = self.inner.registry.lock().ok()?;
        if let Some(ws) = registry.get(name) {
            return Some(ws.clone());
        }
        let mut by_dir = registry.workspaces.iter().filter(|ws| {
            ws.resolve_dir(self.app_data())
                .file_name()
                .is_some_and(|dir| dir == name)
        });
        match (by_dir.next(), by_dir.next()) {
            (Some(ws), None) => Some(ws.clone()),
            _ => None,
        }
    }

    /// [`stack::spawn_engine`] for `ws`, remembering the new engine's stamp
    /// key. Every gateway spawn goes through here, so no engine it starts
    /// misses its key in the table.
    fn spawn_engine_for(
        &self,
        ws: &Workspace,
        resolved_dir: &Path,
        provisioned: &postgres::Provisioned,
    ) -> std::io::Result<std::process::Child> {
        self.forget_engine_contract(&ws.id);
        if let Some(scope) = &self.inner.disposable {
            scope.validate_workspace(resolved_dir)?;
        }
        let restart_span =
            self.inner
                .restart_spans
                .lock()
                .unwrap()
                .remove(&ws.id)
                .map(|mut span| {
                    span.spawn_requested_at_ms = Some(restart_timestamp_ms());
                    serde_json::json!(span).to_string()
                });
        let spawned = stack::spawn_engine(
            &self.inner.engine_bin,
            ws,
            resolved_dir,
            &provisioned.database_url,
            self.inner.gateway_port,
            stack::EngineLaunch {
                proto: self.engine_scheme(),
                disposable: self.inner.disposable.is_some(),
                database: stack::DatabaseProvenance::of(provisioned),
                restart_span: restart_span.as_deref(),
                preview_key: Some(&lucidos_gateway_stamp::frontend_preview::key(
                    self.gateway_id(),
                )),
            },
        )?;
        // A failed handover drops the old engine's key too, so the idle
        // re-key sees this engine as keyless.
        if let Ok(mut keys) = self.inner.stamp_keys.write() {
            match spawned.stamp_key {
                Some(key) => keys.insert(ws.id.clone(), Arc::new(key)),
                None => keys.remove(&ws.id),
            };
        }
        Ok(spawned.child)
    }

    fn set_route(&self, id: &str, engine: EngineAddress) {
        self.forget_engine_contract(id);
        if let Ok(mut r) = self.inner.routes.write() {
            r.insert(id.to_string(), engine);
        }
    }

    /// List a workspace a test controls, so the proxy has somewhere to route.
    #[cfg(test)]
    pub(crate) fn register_for_test(&self, ws: Workspace) {
        self.inner
            .registry
            .lock()
            .expect("an unpoisoned registry in a test")
            .add(ws)
            .expect("registering a test workspace");
    }

    #[cfg(test)]
    pub(crate) fn replace_workspace_for_test(&self, ws: Workspace) {
        let mut registry = self.inner.registry.lock().unwrap();
        registry.remove(&ws.id).unwrap();
        registry.add(ws).unwrap();
    }

    /// Refuse an agent's act on a workspace that is not machine-made, read
    /// from the registry now.
    pub(crate) fn refuse_agent_unless_machine_made(
        &self,
        id: &str,
        verb: &str,
    ) -> Result<(), ApiError> {
        let ws = self
            .inner
            .registry
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("workspace not found"))?;
        refuse_unless_machine_made(&ws, verb)
    }

    #[cfg(test)]
    pub(crate) fn registry_snapshot_for_test(&self) -> registry::Registry {
        self.inner.registry.lock().unwrap().clone()
    }

    #[cfg(test)]
    pub(crate) fn registry_path_for_test(&self) -> PathBuf {
        self.inner.storage.registry_path.clone()
    }

    /// Point `id` at an engine socket a test controls. That lets a hop run end
    /// to end against a capturing upstream rather than a real engine.
    #[cfg(test)]
    pub(crate) fn set_route_for_test(&self, id: &str, engine: EngineAddress) {
        self.set_route(id, engine);
    }

    fn clear_route(&self, id: &str) {
        self.forget_engine_contract(id);
        if let Ok(mut r) = self.inner.routes.write() {
            r.remove(id);
        }
    }

    fn forget_engine_contract(&self, id: &str) {
        if let Ok(mut c) = self.inner.engine_contracts.write() {
            c.remove(id);
        }
    }

    /// Leave `id`'s engine keyless, so the idle re-key respawns it.
    fn forget_stamp_key(&self, id: &str) {
        if let Ok(mut keys) = self.inner.stamp_keys.write() {
            keys.remove(id);
        }
    }

    /// Drop the route and the boot-window state for a workspace that no longer
    /// has a running engine. What every teardown owes, whether a person asked
    /// for it ([`Self::stop_workspace`]) or an external engine simply exited
    /// ([`SuperviseAction::Release`]).
    pub(crate) fn clear_runtime_state(&self, id: &str) {
        self.clear_route(id);
        self.forget_stamp_key(id);
        // No live route means the next open lazy-starts fresh. Drop any stale
        // boot phase, so that open begins from the default splash label. Drop
        // any terminal failure too, so the retry is judged on its own merits.
        self.clear_boot_phase(id);
        self.clear_boot_failure(id);
    }

    /// Remember that the gateway has just stopped `id`'s engine.
    ///
    /// Only the paths that actually SIGNAL an engine record one. A stop of a
    /// workspace the gateway holds no stack for signals nothing, so there is no
    /// draining engine for [`adoptable_after_stop`] to guard against.
    fn record_stop(&self, id: &str) {
        if let Ok(mut stops) = self.inner.stopped_at.write() {
            stops.insert(id.to_string(), chrono::Utc::now());
        }
    }

    /// Forget `id`'s stop: it has a stack again, or it is gone from the
    /// registry. Either way the record no longer describes anything.
    pub(crate) fn clear_stop(&self, id: &str) {
        if let Ok(mut stops) = self.inner.stopped_at.write() {
            stops.remove(id);
        }
    }

    /// When the gateway last stopped `id`'s engine, if it has not started one
    /// since.
    fn stop_record(&self, id: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        self.inner.stopped_at.read().ok()?.get(id).copied()
    }

    /// Start a fresh boot window for a cold start or requested restart.
    fn start_boot_phase(&self, id: &str, phase: BootPhase) {
        if let Ok(mut p) = self.inner.boot_phases.write() {
            p.insert(
                id.to_string(),
                BootProgress {
                    phase,
                    since: Instant::now(),
                },
            );
        }
    }

    /// Keep the episode's original start time across supervisor retries.
    fn set_boot_phase(&self, id: &str, phase: BootPhase) {
        if let Ok(mut p) = self.inner.boot_phases.write() {
            p.entry(id.to_string())
                .or_insert_with(|| BootProgress {
                    phase,
                    since: Instant::now(),
                })
                .phase = phase;
        }
    }

    /// Late engine telemetry can update an open window only.
    pub(crate) fn update_boot_phase(&self, id: &str, phase: BootPhase) {
        if let Ok(mut p) = self.inner.boot_phases.write() {
            if let Some(progress) = p.get_mut(id) {
                progress.phase = phase;
            }
        }
    }

    /// Drop any boot phase for `id`, so a later cold open starts from the
    /// default label rather than a stale phase from the previous boot.
    pub fn clear_boot_phase(&self, id: &str) {
        if let Ok(mut p) = self.inner.boot_phases.write() {
            p.remove(id);
        }
    }

    /// Record a boot failure for `id` (see [`GatewayInner::boot_failures`]).
    /// Producers are listed in [`lucidos_gateway_base::boot_failure`]: the `boot-failure`
    /// control endpoint, provisioning and spawn, offline restore, and the
    /// supervisor's give-up.
    pub fn set_boot_failure(&self, id: &str, failure: BootFailure) {
        if failure.is_terminal() {
            let dir = self.inner.registry.lock().ok().and_then(|registry| {
                registry
                    .get(id)
                    .map(|workspace| workspace.resolve_dir(self.app_data()))
            });
            if let Some(dir) = dir {
                if let Err(e) = lucidos_diagnostic_log::fault::Inbox::new(&dir)
                    .record(lucidos_diagnostic_log::fault::FaultKind::BootFailure)
                {
                    lucidos_gateway_base::log_legacy!(
                        "[InternalFault] could not queue boot failure: {}",
                        e
                    );
                }
            }
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] '{}' boot failure ({}): {}",
            id,
            if failure.is_terminal() {
                "terminal"
            } else {
                "retrying"
            },
            failure.message()
        );
        if let Ok(mut f) = self.inner.boot_failures.write() {
            f.insert(id.to_string(), failure);
        }
    }

    /// Record the supervisor's give-up for `id`, unless a terminal failure is
    /// already there, and return whichever one is kept. An engine report can
    /// land after the tick read the map, and its cause beats the give-up's.
    fn record_give_up(&self, id: &str, give_up: BootFailure) -> BootFailure {
        // One write lock for the check and the insert, so no report lands
        // between them.
        let Ok(mut failures) = self.inner.boot_failures.write() else {
            return give_up;
        };
        if let Some(terminal) = failures.get(id).filter(|f| f.is_terminal()) {
            return terminal.clone();
        }
        failures.insert(id.to_string(), give_up.clone());
        drop(failures);
        lucidos_gateway_base::log_legacy!("[Gateway] '{}' gave up: {}", id, give_up.message());
        give_up
    }

    /// Drop any boot failure for `id`. Never call this from `MarkUnhealthy`,
    /// which is the state the message exists to explain.
    fn clear_boot_failure(&self, id: &str) {
        if let Ok(mut f) = self.inner.boot_failures.write() {
            f.remove(id);
        }
    }

    /// The boot failure recorded for `id` this boot episode, if any.
    pub(crate) fn boot_failure(&self, id: &str) -> Option<BootFailure> {
        self.inner.boot_failures.read().ok()?.get(id).cloned()
    }

    /// The boot-splash label for `id`. A TERMINAL failure never reaches here:
    /// the caller routes it to [`proxy::failed_page`], which drops the
    /// auto-refresh. See [`splash_label`] for the ranking.
    fn boot_splash_label(&self, id: &str) -> String {
        let phase = self
            .inner
            .boot_phases
            .read()
            .ok()
            .and_then(|p| p.get(id).map(|bp| bp.phase));
        splash_label(self.boot_failure(id).as_ref(), phase)
    }

    /// How long `id`'s current boot window has been open. Cheap `RwLock` read
    /// off the stack-mutex path, so it is safe on the proxy hot path.
    fn boot_elapsed(&self, id: &str) -> Option<Duration> {
        self.inner
            .boot_phases
            .read()
            .ok()
            .and_then(|p| p.get(id).map(|bp| bp.since.elapsed()))
    }

    /// The single workspace's slug when exactly one is registered, else `None`.
    fn sole_workspace(&self) -> Option<String> {
        let reg = self.inner.registry.lock().unwrap();
        if reg.workspaces.len() == 1 {
            Some(reg.workspaces[0].id.clone())
        } else {
            None
        }
    }

    // ── Status ───────────────────────────────────────────────────────────────

    /// Per-workspace status in registry order (stable for the picker).
    ///
    /// An entry with no stack reports as stopped, and that is a real answer
    /// rather than a default: an engine answering on the registered port is
    /// adopted within one supervise tick, so it HAS a stack by the time anyone
    /// reads this. See [`Self::adopt_running_engines`].
    pub async fn list_status(&self) -> Vec<WorkspaceStatus> {
        let order: Vec<Workspace> = {
            let reg = self.inner.registry.lock().unwrap();
            reg.workspaces.clone()
        };
        // Snapshot the stack handles, then release the map lock before locking
        // individual stacks: the supervisor can hold a stack mutex across a
        // multi-second health probe, and pinning the whole map meanwhile would
        // stall create/delete and the picker's 2s poll.
        let stacks: HashMap<String, Arc<AsyncMutex<StackRuntime>>> =
            self.inner.stacks.lock().await.clone();
        let mut out = Vec::with_capacity(order.len());
        for ws in order {
            if self.snapshot_restore_blocks(&ws.id) {
                let cleanup_failure = self.cleanup_failure(&ws.id);
                let health = if cleanup_failure.is_some() {
                    Health::Unhealthy
                } else {
                    Health::Restoring
                };
                let last_error = cleanup_failure
                    .or_else(|| self.snapshot_restore_failure(&ws.id))
                    .map(str::to_owned);
                let path = ws.resolve_dir(self.app_data());
                let mut status = WorkspaceStatus::without_engine(&ws, path, health, last_error);
                status.delete_interrupted = cleanup_failure.is_some();
                status.relocation_skipped = self.relocation_skip(&ws);
                out.push(status);
                continue;
            }
            let mut status = match stacks.get(&ws.id) {
                Some(stack) => {
                    let mut status = stack.lock().await.status();
                    if status.health == Health::Healthy && status.last_error.is_none() {
                        status.last_error = self.snapshot_rollback_notice(&ws.id);
                    }
                    status
                }
                None => WorkspaceStatus::without_engine(
                    &ws,
                    ws.resolve_dir(self.app_data()),
                    Health::Unhealthy,
                    Some("not started".to_string()),
                ),
            };
            status.relocation_skipped = self.relocation_skip(&ws);
            out.push(status);
        }
        out
    }

    /// Each row with the count from the inbox of the device that will open it.
    /// The shared count must never substitute for a failed personal read.
    pub async fn list_status_for_device(
        &self,
        device: Option<&auth::AuthenticatedDevice>,
        held: bool,
    ) -> Vec<WorkspaceStatus> {
        let rows = self.list_status().await;
        let Some(device) = device else { return rows };
        futures::future::join_all(rows.into_iter().map(|mut row| async move {
            row.unread_count = None;
            if row.health == Health::Healthy && self.stamp_key(&row.id).is_some() {
                row.unread_count = self.device_unread(&row.id, device, held).await;
            }
            row
        }))
        .await
    }

    /// `device`'s own unread count in workspace `id`.
    ///
    /// With `held`, the row subscription holds each count between two frames
    /// that could move it, and a row with no live subscription says `None`.
    /// Without it the engine is asked every time: a push badge is sent once,
    /// and must never carry a count older than the event that caused it.
    async fn device_unread(
        &self,
        id: &str,
        device: &auth::AuthenticatedDevice,
        held: bool,
    ) -> Option<u64> {
        let stack = self.inner.stacks.lock().await.get(id).cloned()?;
        if !held {
            return self.read_device_unread(id, device).await;
        }

        let pending = {
            let runtime = stack.lock().await;
            let (count, epoch) = runtime.row_subscription.device_unread(&device.id)?;
            if count.is_some() {
                return count;
            }
            let key = DeviceUnreadReadKey {
                workspace_stack: Arc::as_ptr(&stack) as usize,
                device_id: device.id.clone(),
                epoch,
            };
            let mut reads = self.inner.device_unread_reads.lock().unwrap();
            if let Some(read) = reads.get(&key).and_then(WeakShared::upgrade) {
                read
            } else {
                // INVARIANT: The map owns no requests after their last waiter leaves.
                reads.retain(|_, read| read.upgrade().is_some());
                let (state, id, device, stack) = (
                    self.clone(),
                    id.to_owned(),
                    device.clone(),
                    Arc::clone(&stack),
                );
                let read = async move {
                    let count = state.read_device_unread(&id, &device).await?;
                    stack
                        .lock()
                        .await
                        .row_subscription
                        .remember_device(epoch, &device.id, count);
                    Some(count)
                }
                .boxed()
                .shared();
                reads.insert(key, read.downgrade().expect("new read is pending"));
                read
            }
        };
        pending.await
    }

    async fn read_device_unread(
        &self,
        id: &str,
        device: &auth::AuthenticatedDevice,
    ) -> Option<u64> {
        let read = async {
            let prefix = format!("/{id}/");
            let req = axum::http::Request::get(format!("{prefix}api/v1/notifications?limit=0"))
                .extension(device.clone())
                .body(axum::body::Body::empty())
                .ok()?;
            let response = serve_workspace(self, id, &prefix, req).await;
            if !response.status().is_success() {
                return None;
            }
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .ok()?;
            serde_json::from_slice::<serde_json::Value>(&body)
                .ok()?
                .get("unread_count")?
                .as_u64()
        };
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .ok()
            .flatten()
    }

    /// The shared unread total across healthy workspaces, for the dock badge.
    /// It sums what each row subscription last read. An engine older than
    /// the row stream has no subscription, so it is asked directly: its
    /// count must not drop out of the total while it waits to go idle.
    pub async fn shared_unread_total(&self) -> u64 {
        // Snapshot the stack handles first, as `list_status` does, so a held
        // stack mutex never stalls this read across the whole map.
        let stacks: Vec<Arc<AsyncMutex<StackRuntime>>> =
            self.inner.stacks.lock().await.values().cloned().collect();
        let mut counts = Vec::with_capacity(stacks.len());
        let mut without_stream = Vec::new();
        for stack in stacks {
            let s = stack.lock().await;
            if s.health != Health::Healthy {
                continue;
            }
            if s.row_subscription.engine_lacks_stream() {
                // The routed engine is the one the proxy reaches.
                without_stream.extend(self.route(&s.ws.id));
            } else {
                counts.push(s.last_unread);
            }
        }
        let asked = without_stream.iter().map(stack::fetch_unread_count);
        counts.extend(futures::future::join_all(asked).await);
        sum_unread(counts)
    }

    // ── Self-update (reload onto a rebuilt binary) ─────────────────────────────

    /// This process's baked build id.
    pub fn build_id(&self) -> &'static str {
        GATEWAY_BUILD_ID
    }

    /// True under the packaged desktop runtime. The picker hides the dev-only
    /// self-reload control when this is set.
    pub fn packaged(&self) -> bool {
        self.inner.packaged
    }

    /// Whether the on-disk gateway binary is NEWER than this running process,
    /// so a rebuild is waiting to be adopted via [`Self::reload_gateway`]. Cheap
    /// on the steady path: it forks `current_exe --build-id` only when the
    /// binary's mtime has moved, and the direction probe rides the same cache.
    ///
    /// **Newer, not merely different** ([`lucidos_gateway_base::build_id::disk_id_is_upgrade`]).
    /// `reload_gateway` re-execs onto whatever is on disk, so a bare
    /// `disk != running` would walk the machine's only gateway BACKWARDS onto an
    /// older binary another build left in `target/`. Anything indeterminate
    /// keeps the difference test, so this removes a false positive without
    /// adding a way to miss a real update.
    pub async fn gateway_update_available(&self) -> bool {
        let Some(exe) = self.inner.exe_path.clone() else {
            return false;
        };
        if !lucidos_gateway_base::build_id::may_start(&exe, self.inner.packaged) {
            return false;
        }
        let mtime = gateway_binary_mtime(&exe);
        // Fast path: mtime unchanged since the last check → reuse the verdict.
        {
            let cache = self.inner.binary_check.lock().unwrap();
            if mtime.is_some() && cache.last_mtime == mtime {
                return cache.update_available;
            }
        }
        // mtime moved (or first check): ask the on-disk binary for its build id.
        let disk_id = match tokio::process::Command::new(&exe)
            .arg("--build-id")
            .output()
            .await
        {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
            // Cannot read the on-disk id (binary mid-rewrite, spawn failure), so
            // report no update and let the next poll retry once mtime settles.
            _ => return false,
        };
        let update_available =
            lucidos_gateway_base::build_id::disk_id_is_upgrade(&exe, &disk_id, GATEWAY_BUILD_ID)
                .await;
        let mut cache = self.inner.binary_check.lock().unwrap();
        cache.last_mtime = mtime;
        cache.disk_id = Some(disk_id);
        cache.update_available = update_available;
        update_available
    }

    /// The machine's release check (ADR 0108), for the control plane and the
    /// backstop timer.
    pub fn release_check(&self) -> &release_check::ReleaseCheck {
        &self.inner.release_check
    }

    /// The machine's slowness watch (ADRs 0274, 0283), for the control plane,
    /// the supervisor and the sampler loop.
    pub fn slowness(&self) -> &slowness::Slowness {
        &self.inner.slowness
    }

    /// The update relay to the desktop client (ADR 0338).
    pub fn update_relay(&self) -> &lucidos_gateway_releases::update_relay::UpdateRelay {
        &self.inner.update_relay
    }

    /// How to find each RUNNING engine's pid, for [`Self::lucidos_roots`]: the
    /// child this gateway spawned, or the directory of one it adopted.
    ///
    /// Only live stacks, never the registry. A stopped workspace keeps its
    /// pidfile, and once the OS reuses that pid it names somebody else's app.
    async fn running_engines(&self) -> Vec<RunningEngine> {
        let stacks: Vec<_> = self.inner.stacks.lock().await.values().cloned().collect();
        let mut engines = Vec::with_capacity(stacks.len());
        for stack in stacks {
            let s = stack.lock().await;
            engines.push(match &s.engine {
                Some(child) => RunningEngine::Child(child.id()),
                None => RunningEngine::Adopted(s.resolved_dir.clone()),
            });
        }
        engines
    }

    /// The process trees whose memory counts as Lucidos: this gateway, every
    /// running engine, and the embedded postmaster.
    ///
    /// An engine adopted after a gateway restart is not this process's child:
    /// it was reparented when the gateway that spawned it exited. Its pidfile
    /// names it instead, while its owner lock is held. Blocking: it reads files.
    fn lucidos_roots(&self, engines: Vec<RunningEngine>) -> Vec<i32> {
        let engines = engines.into_iter().filter_map(|engine| match engine {
            RunningEngine::Child(pid) => Some(pid),
            RunningEngine::Adopted(dir) => stack::live_engine_pid(&dir),
        });
        let postmaster = match self.inner.storage.pg_backend {
            PgBackend::Embedded { .. } => {
                postgres::read_postmaster_pid(&postgres::embedded_data_dir(self.app_data()))
            }
            PgBackend::Docker { .. } => None,
        };
        std::iter::once(std::process::id())
            .chain(engines)
            .map(|pid| pid as i32)
            .chain(postmaster)
            .collect()
    }

    /// The directories whose disk the slowness warning watches: every running
    /// workspace, and the app data directory that holds the packaged
    /// Postgres cluster.
    async fn slowness_volumes(&self) -> Vec<PathBuf> {
        let stacks: Vec<_> = self.inner.stacks.lock().await.values().cloned().collect();
        let mut volumes = Vec::with_capacity(stacks.len() + 1);
        for stack in stacks {
            volumes.push(stack.lock().await.resolved_dir.clone());
        }
        volumes.push(self.app_data().clone());
        volumes
    }

    /// Every Lucidos install on this machine, scanned fresh.
    ///
    /// Deliberately NOT folded into `gateway_status`, which the picker polls
    /// every two seconds. This walks directories and reads a plist, and its one
    /// reader is a Settings page somebody opened.
    pub fn install_inventory(&self) -> lucidos_installs::Inventory {
        lucidos_gateway_base::installs::inventory(
            self.inner.install_roots.as_ref(),
            self.inner.exe_path.clone(),
            self.app_data(),
        )
    }

    /// Re-exec this process onto the on-disk binary, keeping the PID so the
    /// supervisor keeps `wait`ing and the pidfile stays valid. The fresh
    /// `main()` re-adopts the running engines (see [`Self::boot_all`]). This is
    /// the ONLY in-place gateway restart: SIGUSR1 is its permanent stop, not a
    /// restart (see `scripts/lib/gateway_supervisor.sh`).
    ///
    /// Returns after scheduling the exec so the HTTP caller still gets its
    /// response. `execv` only returns on failure, and then we keep the current
    /// image.
    ///
    /// `restart_after` hands one workspace to the new image, which restarts it
    /// once it has adopted the running engines (ADR 0461). If the exec fails,
    /// this image restarts it instead, so the switch still happens.
    pub fn reload_gateway(&self, restart_after: Option<&str>) -> Result<(), BoxError> {
        self.reload_gateway_for(|scheduled| {
            scheduled.merge(restart_after.map(|id| (id.to_string(), Handover::Restart)));
        })
    }

    /// Prepare the handover under the reload lock, after validating the exec.
    /// This keeps the signal and handover together when joining a pending exec.
    fn reload_gateway_for(&self, prepare: impl FnOnce(&mut ReloadRequest)) -> Result<(), BoxError> {
        if self.inner.disposable.is_some() {
            return Err("disposable gateways cannot reload".into());
        }
        // Held until the reload is scheduled, so two callers never both schedule.
        let mut scheduled = self.inner.scheduled_reload.lock().unwrap();
        // A reload already scheduled carries these workspaces too, so two
        // switches in its delay both happen.
        if let Some(scheduled) = scheduled.as_mut() {
            prepare(scheduled);
            return Ok(());
        }
        if !self.inner.handed_over.lock().unwrap().is_empty() || stack::engine_drain_in_progress() {
            return Err("a previous engine handover is still in progress".into());
        }
        let exe = self
            .inner
            .exe_path
            .clone()
            .ok_or("current_exe unavailable — cannot reload")?;
        // Refuse to adopt a binary living in a coding-agent worktree (ADR 0021).
        // Unlike the shell entry points there is no operator here to read an
        // error, so keep the CURRENT image and log loudly.
        if crate::stack::path_is_in_cc_worktree(&exe) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] refusing to reload onto a coding-agent worktree binary: {} \
                 — staying on the current image. Relaunch the stack from the real \
                 checkout (./scripts/web-dev.sh -w <workspace> -b).",
                exe.display()
            );
            return Err("gateway binary lives in a coding-agent worktree — \
                        relaunch from the real checkout"
                .into());
        }
        refuse_bypassed_store(&exe)?;
        let mut first = ReloadRequest::default();
        prepare(&mut first);
        *scheduled = Some(first);
        drop(scheduled);
        lucidos_gateway_base::log_legacy!(
            "[Gateway] reload requested — re-exec {} (build id {})",
            exe.display(),
            GATEWAY_BUILD_ID
        );
        let me = self.clone();
        tokio::spawn(async move {
            // Give the 202 response time to flush before we replace the image.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (err, handover) = {
                // Held through the exec. A switch arriving now waits, and the
                // exec drops its request. It fails visibly rather than joining
                // a reload this exec would cancel.
                let mut scheduled = me.inner.scheduled_reload.lock().unwrap();
                let request = scheduled.as_ref().expect("reload remains scheduled");
                let handover: Vec<_> = request
                    .handover
                    .iter()
                    .map(|(id, kind)| (id.clone(), *kind))
                    .collect();
                let args = reload_args(std::env::args().skip(1), &handover);
                use std::os::unix::process::CommandExt;
                // `.exec()` replaces this process image and never returns on
                // success. Env is inherited; argv mirrors the original launch.
                // CLOEXEC on the listening socket (Rust default) frees the port
                // for the new image. Two descriptors cross the exec: the owner
                // lock, so no other launch can take the data dir in between
                // (ADR 0438), and the stamp-key pipe.
                let mut cmd = std::process::Command::new(&exe);
                cmd.args(&args);
                // The running engines keep their keys, so the new image must
                // too. Lost here, they come back as each engine is re-keyed.
                let keys = me.stamp_keys_snapshot();
                let key_pipe = match crate::stamp_handover::pipe_for_exec(&keys) {
                    Ok(pipe) => Some(pipe),
                    Err(e) => {
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] reload hands over no stamp keys: {e}"
                        );
                        None
                    }
                };
                if let Some(pipe) = &key_pipe {
                    use std::os::fd::AsRawFd as _;
                    let fd = pipe.as_raw_fd();
                    cmd.env(
                        crate::stamp_handover::INHERITED_STAMP_KEYS_FD_ENV,
                        fd.to_string(),
                    );
                    // SAFETY: runs immediately before `execve`, in this process,
                    // and only clears one descriptor flag.
                    unsafe {
                        cmd.pre_exec(move || {
                            libc::fcntl(fd, libc::F_SETFD, 0);
                            Ok(())
                        });
                    }
                }
                if let Some(&fd) = OWNER_LOCK_FD.get() {
                    cmd.env(INHERITED_LOCK_FD_ENV, fd.to_string());
                    // SAFETY: runs immediately before `execve`, in this process,
                    // and only clears one descriptor flag.
                    unsafe {
                        cmd.pre_exec(move || {
                            libc::fcntl(fd, libc::F_SETFD, 0);
                            Ok(())
                        });
                    }
                }
                let restart_spans: BTreeMap<_, _> = {
                    let spans = me.inner.restart_spans.lock().unwrap();
                    let exec_attempted_at_ms = Some(restart_timestamp_ms());
                    handover
                        .iter()
                        .filter_map(|(id, _)| {
                            let mut span = spans.get(id)?.clone();
                            span.exec_attempted_at_ms = exec_attempted_at_ms;
                            Some((id.clone(), span))
                        })
                        .collect()
                };
                cmd.env(
                    RELOAD_RESTART_SPANS_ENV,
                    serde_json::json!(restart_spans).to_string(),
                );
                let metadata = GatewayReloadMetadata {
                    drains: request.drains.clone(),
                    binary: me.inner.binary_check.lock().unwrap().observed_binary(),
                };
                cmd.env(RELOAD_METADATA_ENV, serde_json::json!(metadata).to_string());
                let err = cmd.exec();
                me.inner.restart_spans.lock().unwrap().extend(restart_spans);
                if let Some(&fd) = OWNER_LOCK_FD.get() {
                    // SAFETY: the exec failed, so this image keeps running.
                    // Restore close-on-exec, or every engine spawned next
                    // inherits the lock.
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
                }
                // The exec failed, so this image keeps its keys and the pipe
                // closes here.
                drop(key_pipe);
                // Before the reload lock drops, so a Stop from here on
                // finds each start and cancels it.
                me.keep_fallbacks_handed_over(&handover);
                *scheduled = None;
                (err, handover)
            };
            lucidos_gateway_base::log_legacy!(
                "[Gateway] reload re-exec failed, staying on current image: {err}"
            );
            me.finish_on_this_image(handover).await;
        });
        Ok(())
    }

    fn defer_start_to_reload(&self, id: &str) -> bool {
        let mut scheduled = self.inner.scheduled_reload.lock().unwrap();
        let Some(scheduled) = scheduled.as_mut() else {
            return false;
        };
        if scheduled.drains.contains_key(id) {
            scheduled.merge([(id.to_owned(), Handover::Start)]);
        }
        scheduled.handover.contains_key(id)
    }

    pub(crate) fn hand_over_scheduled(&self, id: &str) -> bool {
        let scheduled = self.inner.scheduled_reload.lock().unwrap();
        scheduled.as_ref().is_some_and(|request| {
            request.handover.contains_key(id) || request.drains.contains_key(id)
        }) || self.inner.handed_over.lock().unwrap().contains(id)
    }

    // Check while holding the stack lock so the handover and a probe cannot
    // both decide to spawn a successor.
    fn reload_owns_respawn(&self, id: &str) -> bool {
        let scheduled = self.inner.scheduled_reload.lock().unwrap();
        scheduled
            .as_ref()
            .is_some_and(|request| request.handover.get(id) == Some(&Handover::Respawn))
            || self.inner.handed_over.lock().unwrap().contains(id)
    }

    /// Keep pending starts and respawns cancellable after an exec failure.
    fn keep_fallbacks_handed_over(&self, handover: &[(String, Handover)]) {
        let starts = handover
            .iter()
            .filter(|(_, kind)| *kind != Handover::Restart)
            .map(|(id, _)| id.clone());
        self.inner.handed_over.lock().unwrap().extend(starts);
    }

    /// Do on this image what a failed re-exec would have handed over.
    async fn finish_on_this_image(&self, handover: Vec<(String, Handover)>) {
        for (id, kind) in handover {
            match kind {
                Handover::Restart => self.respawn_on_this_image(&id).await,
                Handover::Start => self.start_handed_over(&id).await,
                Handover::Respawn => self.respawn_handed_over(&id).await,
            }
        }
    }

    /// Whether a restart should move the gateway onto a newer on-disk binary
    /// first, so the engine it respawns comes from the new gateway (ADR 0461).
    /// Dev only: a packaged gateway moves with its app, through the updater.
    async fn gateway_moves_first(&self) -> bool {
        !self.inner.packaged && self.gateway_update_available().await
    }

    /// Respawn `id` on this image, for a hand-over whose re-exec failed.
    async fn respawn_on_this_image(&self, id: &str) {
        let operation = self.workspace_operation(id).await;
        let Some(stack) = self.inner.stacks.lock().await.get(id).cloned() else {
            return;
        };
        self.respawn_requested(&mut *stack.lock().await, &operation)
            .await;
    }

    /// A respawn somebody asked for, as opposed to the supervisor's retries,
    /// so its attempt count starts over.
    async fn respawn_requested(&self, s: &mut StackRuntime, operation: &OperationGuard) {
        self.respawn_stack(s, RespawnWindow::Fresh(operation)).await;
    }

    /// Restart a workspace the previous image handed over. Its engine kept
    /// running across the re-exec, so wait until this image has adopted it.
    /// Restarting before that would adopt the old engine instead of replacing
    /// it (ADR 0461).
    async fn restart_handed_over(&self, id: &str) {
        let deadline = Instant::now() + HANDOVER_ADOPT_WAIT;
        while !self.inner.stacks.lock().await.contains_key(id) {
            if !self.still_handed_over(id) {
                return;
            }
            if Instant::now() >= deadline {
                self.replace_unadopted_engine(id).await;
                return;
            }
            tokio::time::sleep(HANDOVER_ADOPT_POLL).await;
            self.adopt_running_engines().await;
        }
        if !self.take_handed_over(id) {
            return;
        }
        // Never `restart_workspace`: it starts a workspace a Stop just took down.
        let restarted = self
            .restart_running(&[id], None, |_| std::future::ready(true))
            .await;
        if let [(_, Err(e))] = restarted.as_slice() {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] restart of '{id}' handed over by the reload failed: {e}"
            );
        }
    }

    /// Start a stopped workspace the previous image handed over. It had no
    /// engine to adopt, so start it at once. Claimed under the operation lock,
    /// so a Stop either cancels the start or lands after it.
    async fn start_handed_over(&self, id: &str) {
        let operation = self.workspace_operation(id).await;
        if !self.take_handed_over(id) {
            return;
        }
        self.start_holding_operation(id, operation).await;
    }

    /// A replacement uses the same port and starts behind the owner lock.
    async fn respawn_handed_over(&self, id: &str) {
        let operation = self.workspace_operation(id).await;
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        let mut runtime = match &stack {
            Some(stack) => Some(stack.lock().await),
            None => None,
        };
        if !self.still_handed_over(id) {
            return;
        }
        if self.snapshot_restore_blocks(id) {
            self.take_handed_over(id);
            self.inner.restart_spans.lock().unwrap().remove(id);
            return;
        }
        if let Some(s) = runtime.as_deref_mut() {
            self.clear_stop(id);
            self.respawn_stack(s, RespawnWindow::AlreadyDraining(&operation))
                .await;
        } else {
            let ws = self.inner.registry.lock().unwrap().get(id).cloned();
            if let Some(ws) = ws {
                let dir = ws.resolve_dir(self.app_data());
                let ws = self.relocate_once_stopped(&operation, ws, &dir).await;
                self.bring_up_engine(ws, EngineStart::ReplaceDraining).await;
            }
        }
        self.take_handed_over(id);
    }

    /// Reapers cross the exec even when Stop cancels the replacement.
    fn launch_reload_respawns(
        &self,
        handover: &[(String, Handover)],
        drains: BTreeMap<String, stack::EngineDrain>,
        snapshot_recovery: &HashSet<String>,
    ) -> HashSet<String> {
        let mut skip_boot: HashSet<_> = drains.keys().cloned().collect();
        for (id, drain) in drains {
            let ws = self.inner.registry.lock().unwrap().get(&id).cloned();
            if let Some(ws) = ws {
                if !snapshot_recovery.contains(&id) {
                    self.record_stop(&id);
                }
                drain.resume(&ws.resolve_dir(self.app_data()));
            }
        }
        for (id, kind) in handover {
            if *kind == Handover::Respawn && !snapshot_recovery.contains(id) {
                skip_boot.insert(id.clone());
                let state = self.clone();
                let id = id.clone();
                tokio::spawn(async move { state.respawn_handed_over(&id).await });
            }
        }
        skip_boot.extend(snapshot_recovery.iter().cloned());
        skip_boot
    }

    /// Whether `id` still waits for its hand-over restart, or a Stop took it out.
    fn still_handed_over(&self, id: &str) -> bool {
        let waiting = self.inner.handed_over.lock().unwrap().contains(id);
        if !waiting {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{id}' was stopped during the reload; not restarting it"
            );
        }
        waiting
    }

    /// Claim `id`'s hand-over restart, unless a Stop took it out first.
    fn take_handed_over(&self, id: &str) -> bool {
        let taken = self.inner.handed_over.lock().unwrap().remove(id);
        if !taken {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{id}' was stopped during the reload; not restarting it"
            );
        }
        taken
    }

    /// Finish a handed-over restart whose engine this image never adopted.
    /// Signal the engine directly, wait for it to let go of the workspace, then
    /// start the workspace fresh. Starting it while the old engine answers
    /// would adopt that engine, and the switch would silently not happen.
    async fn replace_unadopted_engine(&self, id: &str) {
        if self.snapshot_restore_blocks(id) {
            self.take_handed_over(id);
            return;
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] '{id}' was not adopted within {HANDOVER_ADOPT_WAIT:?}; replacing its engine"
        );
        let Some(ws) = self.inner.registry.lock().unwrap().get(id).cloned() else {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] handed-over workspace '{id}' is no longer registered"
            );
            return;
        };
        let dir = ws.resolve_dir(self.app_data());
        let sigusr1_at_ms = stack::reclaim_stale_engine(&dir).then(restart_timestamp_ms);
        // The draining engine still answers, so without this record a
        // discovery pass adopts it and the start below finds it installed.
        self.record_stop(id);
        let deadline = Instant::now() + HANDOVER_ADOPT_WAIT;
        while stack::live_engine_pid(&dir).is_some() && Instant::now() < deadline {
            tokio::time::sleep(HANDOVER_ADOPT_POLL).await;
        }
        // Claimed under the operation lock, so a Stop either cancels the start
        // or lands after it.
        let operation = self.workspace_operation(id).await;
        if !self.take_handed_over(id) {
            return;
        }
        if let Some(span) = self.inner.restart_spans.lock().unwrap().get_mut(id) {
            span.sigusr1_at_ms = sigusr1_at_ms;
        }
        self.start_holding_operation(id, operation).await;
    }

    // ── Lifecycle ──────────────────────────────────────────────────────────────

    async fn boot_registered_workspaces(
        &self,
        handover: &[(String, Handover)],
        drains: BTreeMap<String, stack::EngineDrain>,
    ) -> HashSet<String> {
        if let Err(error) = self.recover_archive_storage() {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] archive restore recovery needs attention: {error}"
            );
        }
        self.relocate_legacy_workspaces().await;
        let snapshot_recovery = self.recover_snapshot_restores().await;
        let skip_boot = self.launch_reload_respawns(handover, drains, &snapshot_recovery);
        self.adopt_or_start_registered(&skip_boot).await;
        snapshot_recovery
    }

    /// Bring up registered workspaces on gateway startup, concurrently and
    /// failure-isolated. [`should_bring_up`] decides which. One left stopped is
    /// still listed in the picker and starts on an explicit open
    /// ([`Self::lazy_start`]).
    async fn adopt_or_start_registered(&self, skip_boot: &HashSet<String>) {
        // Consumed exactly once, here, before anything is brought up. Empty in
        // dev, where nothing writes the record.
        let restore: Arc<HashSet<String>> =
            Arc::new(next_boot::take(self.app_data()).into_iter().collect());
        if !restore.is_empty() {
            let mut ids: Vec<&str> = restore.iter().map(String::as_str).collect();
            ids.sort_unstable();
            lucidos_gateway_base::log_legacy!(
                "[Gateway] restoring {} workspace(s) the last shutdown stopped: {}",
                ids.len(),
                ids.join(", ")
            );
        }
        let workspaces: Vec<Workspace> = {
            let reg = self.inner.registry.lock().unwrap();
            reg.workspaces.clone()
        };
        let futures = workspaces
            .into_iter()
            .filter(|ws| !skip_boot.contains(&ws.id) && !self.snapshot_restore_blocks(&ws.id))
            .map(|ws| {
                let me = self.clone();
                let restore = Arc::clone(&restore);
                async move {
                    let dir = ws.resolve_dir(me.app_data());
                    let probe = stack::probe_engine(&me.engine_address_of(&ws), &dir).await;
                    let found = match (probe.outcome, probe.started_by_gateway) {
                        (ProbeOutcome::Healthy, true) => FoundEngine::AGatewaysOwn,
                        (ProbeOutcome::Healthy, false) => FoundEngine::AnotherStarters,
                        _ => FoundEngine::None,
                    };
                    if keyless_until_respawned(found, probe.calls_gateway_over_tls) {
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] '{}' runs an engine older than the https loopback, so it \
                         is respawned once idle",
                            ws.id
                        );
                        me.forget_stamp_key(&ws.id);
                    }
                    match boot_action(&ws, found, &restore) {
                        // `bring_up` re-adopts a healthy engine and only spawns when
                        // none is running, so it is right for both cases.
                        BootAction::Start => me.bring_up(ws).await,
                        BootAction::Adopt => me.adopt_running_engine(ws).await,
                        BootAction::Leave => {}
                    }
                }
            });
        futures::future::join_all(futures).await;
    }

    /// Lazily start a registered-but-stopped workspace for a document
    /// navigation. Guarded by [`GatewayInner::starting`] so a burst of
    /// concurrent requests cannot each spawn a duplicate engine before the stack
    /// lands in `stacks`.
    async fn lazy_start(&self, id: &str) {
        let operation = self.workspace_operation(id).await;
        self.start_holding_operation(id, operation).await;
    }

    async fn start_holding_operation(&self, id: &str, operation: OperationGuard) {
        if self.snapshot_restore_blocks(id) {
            return;
        }
        if self.inner.stacks.lock().await.contains_key(id) {
            return;
        }
        if self.defer_start_to_reload(id) || self.inner.handed_over.lock().unwrap().contains(id) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{id}' starts on the new gateway image, not this one"
            );
            return;
        }
        let Some(_operation) = self.relocate_before_start(id, operation).await else {
            return;
        };
        {
            let mut starting = self.inner.starting.lock().await;
            if !starting.insert(id.to_string()) {
                return; // already being started by another request
            }
        }
        let ws = self.inner.registry.lock().unwrap().get(id).cloned();
        if let Some(ws) = ws {
            lucidos_gateway_base::log_legacy!("[Gateway] lazy-starting '{}' on demand", id);
            self.bring_up(ws).await;
        }
        self.inner.starting.lock().await.remove(id);
    }

    /// Adopt every registered workspace that has no runtime stack and whose
    /// engine is already answering. Run on each supervise tick.
    ///
    /// This is what makes an ADOPTED workspace a real one
    /// ([`Self::adopt_workspace`]). Its caller boots an engine on the port the
    /// registry handed back, and this pass picks that engine up on the next
    /// tick. Without it the entry reports [`Self::list_status`]'s "not started"
    /// for as long as the gateway lives, has no route to proxy over, and cannot
    /// be stopped: every one of those reads the stack map.
    ///
    /// It STARTS nothing. [`Self::bring_up`] is the path that provisions a
    /// database and spawns an engine, and it runs only when somebody asked for
    /// this workspace to be running. Nobody asked here, so what it finds is an
    /// [`EngineKeeper::External`] engine.
    async fn adopt_running_engines(&self) {
        if self.inner.disposable.is_some() {
            return;
        }
        let registered: Vec<Workspace> = {
            let reg = self.inner.registry.lock().unwrap();
            reg.workspaces.clone()
        };
        // A workspace being brought up is not stackless for long, and adopting
        // it from under `bring_up` would displace the engine it just spawned.
        let candidates: Vec<Workspace> = {
            let stacks = self.inner.stacks.lock().await;
            let starting = self.inner.starting.lock().await;
            registered
                .into_iter()
                .filter(|ws| {
                    !stacks.contains_key(&ws.id)
                        && !starting.contains(&ws.id)
                        && !self.snapshot_restore_blocks(&ws.id)
                })
                .collect()
        };
        if candidates.is_empty() {
            return;
        }
        // Concurrently, and with no lock held, for the reason the supervisor's
        // own probe phase spells out: one slow engine must not serialize a pass.
        let found = futures::future::join_all(candidates.iter().map(|ws| {
            let engine = self.engine_address_of(ws);
            let dir = ws.resolve_dir(self.app_data());
            async move { stack::probe_live_engine(&engine, &dir).await }
        }))
        .await;

        for (ws, live) in candidates.into_iter().zip(found) {
            let Some(live) = live else { continue };
            let stop = self.stop_record(&ws.id);
            if !adoptable_after_stop(stop, live.started_at) {
                continue;
            }
            self.adopt_engine_judged_against(ws, stop).await;
        }
    }

    /// [`Self::adopt_running_engine`] for an engine judged adoptable against
    /// the stop record `judged_stop`. A Stop recorded since then wins.
    async fn adopt_engine_judged_against(
        &self,
        ws: Workspace,
        judged_stop: Option<chrono::DateTime<chrono::Utc>>,
    ) {
        let operation = self.workspace_operation(&ws.id).await;
        if self.stop_record(&ws.id) != judged_stop {
            return;
        }
        self.adopt_holding_operation(ws, operation).await;
    }

    /// Install a stack for a workspace whose engine is ALREADY running.
    ///
    /// The shape a gateway restart leaves behind for an engine it reclaims: no
    /// `Child` to wait on, no database provisioned by us, and healthy because it
    /// just answered.
    ///
    /// Guarded by [`GatewayInner::starting`], the guard [`Self::lazy_start`]
    /// takes, so the two can never both install a stack for one id. That matters
    /// more here than there: [`Self::install_stack`] STOPS a displaced engine,
    /// and the engine it would displace is the one just adopted.
    ///
    /// The registry is re-read here, because the caller's probe ran with no lock
    /// held. A delete landing during that probe has already trashed the
    /// directory. A stack and a route for a workspace that no longer exists
    /// would point traffic at whatever is still on the port.
    async fn adopt_running_engine(&self, ws: Workspace) {
        let operation = self.workspace_operation(&ws.id).await;
        self.adopt_holding_operation(ws, operation).await;
    }

    async fn adopt_holding_operation(&self, ws: Workspace, _operation: OperationGuard) {
        if self.snapshot_restore_blocks(&ws.id) {
            return;
        }
        if self.inner.stacks.lock().await.contains_key(&ws.id) {
            return;
        }
        {
            let mut starting = self.inner.starting.lock().await;
            if !starting.insert(ws.id.clone()) {
                return; // a lazy-start is already bringing this one up
            }
        }
        let still_registered = self
            .inner
            .registry
            .lock()
            .unwrap()
            .get(&ws.id)
            .is_some_and(|current| current.port == ws.port);
        if !still_registered {
            self.inner.starting.lock().await.remove(&ws.id);
            return;
        }
        {
            let _guard = self.inner.storage.pg_lock.lock().await;
            if let Err(error) =
                postgres::secure_running_cluster(&self.inner.storage.pg_backend, self.app_data())
            {
                let reason = format!("Could not secure database authentication: {}. Retry or use Switch to new version for this workspace.", error.message);
                lucidos_gateway_base::log_legacy!("[Gateway] {}", reason);
                self.set_boot_failure(&ws.id, BootFailure::retrying(&reason, 1, RESTART_CAP));
                self.inner.starting.lock().await.remove(&ws.id);
                return;
            }
        }
        let stack = StackRuntime {
            resolved_dir: ws.resolve_dir(self.app_data()),
            ws: ws.clone(),
            // Not ours: whoever started this engine gave it its database.
            pg: PgHandle::External,
            engine: None,
            keeper: EngineKeeper::External,
            health: Health::Healthy,
            restart_attempts: 0,
            health_misses: 0,
            // Nothing was spawned, so there is no attempt to date. The
            // supervisor reads this only to pace a respawn, which an external
            // engine never gets.
            last_spawn: None,
            last_error: None,
            last_unread: None,
            last_successful_backup: None,
            row_subscription: Default::default(),
        };
        self.set_route(&ws.id, self.engine_address_of(&ws));
        self.install_stack(&ws.id, stack).await;
        // Already up, so there is no boot window to narrate and nothing failed.
        self.clear_boot_phase(&ws.id);
        self.clear_boot_failure(&ws.id);
        lucidos_gateway_base::log_legacy!(
            "[Gateway] adopted the engine already running for '{}' on :{}",
            ws.id,
            ws.port
        );
        if matches!(
            self.inner.storage.pg_backend,
            postgres::PgBackend::Embedded { .. }
        ) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] embedded Postgres requires passwords. If an older adopted engine loses database access, use Switch to new version for that workspace."
            );
        }
        self.inner.starting.lock().await.remove(&ws.id);
    }

    /// Provision Postgres + adopt-or-spawn the engine for one workspace, then
    /// register its runtime stack + route. Never panics.
    ///
    /// A failure yields a stack whose shape depends on whether retrying it is
    /// worth anything ([`provision_failure_action`]). A RETRYABLE one stays
    /// `Booting` and supervised, so the health monitor works through the restart
    /// budget. A TERMINAL one latches `Unhealthy` at once, and the picker's
    /// Retry or delete is the escape. Either way the reason is recorded as a
    /// boot failure so the splash can explain itself. See ADR 0014.
    async fn bring_up(&self, ws: Workspace) {
        if self.snapshot_restore_blocks(&ws.id) {
            return;
        }
        let ws = self.move_off_legacy_dev_port(ws).await;
        self.bring_up_after_snapshot(ws).await;
    }

    /// Move a dev workspace still registered on its pre-ADR-0821 port to the
    /// same offset on the new base, before anything spawns it there. Every
    /// spawn path runs this. So a fresh gateway's boot or a lazy start cannot
    /// beat the launcher's adopt on the new port.
    ///
    /// An engine that still answers keeps its port: moving it would strand it.
    /// A packaged gateway's ports are its own, so it never moves one.
    async fn move_off_legacy_dev_port(&self, ws: Workspace) -> Workspace {
        if self.inner.packaged {
            return ws;
        }
        let Some(port) = lucidos_gateway_constants::translate_legacy_dev_engine_port(ws.port)
        else {
            return ws;
        };
        let dir = ws.resolve_dir(self.app_data());
        if stack::probe_live_engine(&self.engine_address_of(&ws), &dir)
            .await
            .is_some()
        {
            return ws;
        }
        let mut reg = self.inner.registry.lock().unwrap();
        // The launcher's adopt may have moved the entry since `ws` was read.
        // Its port wins, so never overwrite it with the stale one.
        match reg.get(&ws.id) {
            None => return ws,
            Some(entry) if entry.port != ws.port => {
                return Workspace {
                    port: entry.port,
                    ..ws
                }
            }
            Some(_) => {}
        }
        if let Some(holder) = reg
            .workspaces
            .iter()
            .find(|w| w.id != ws.id && w.port == port)
        {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{}' stays on its old port {}: port {port} belongs to '{}'",
                ws.id,
                ws.port,
                holder.id
            );
            return ws;
        }
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if let Err(e) = lucidos_loopback_listener::bind(&[target]) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{}' stays on its old port {}: port {port} is not free ({e})",
                ws.id,
                ws.port
            );
            return ws;
        }
        let Some(entry) = reg.get_mut(&ws.id) else {
            return ws;
        };
        let old = std::mem::replace(&mut entry.port, port);
        if let Err(e) = reg.save(&self.inner.storage.registry_path) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not save the move of '{}' to port {port}: {e}",
                ws.id
            );
            if let Some(entry) = reg.get_mut(&ws.id) {
                entry.port = old;
            }
            return ws;
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] moved '{}' from its old dev port {old} to {port} (ADR 0821)",
            ws.id
        );
        Workspace { port, ..ws }
    }

    async fn bring_up_after_snapshot(&self, ws: Workspace) {
        self.bring_up_engine(ws, EngineStart::AdoptOrStart).await;
    }

    async fn bring_up_engine(&self, ws: Workspace, start: EngineStart) {
        #[cfg(test)]
        if let Some(probe) = self.inner.snapshot_test.lock().unwrap().clone() {
            assert_eq!(
                self.snapshot_restore_status(&ws.id).unwrap().unwrap().phase,
                probe
                    .spawn_phase
                    .unwrap_or(snapshot_restore::Phase::RolledBack)
            );
            probe.spawned.notify_one();
            return;
        }
        let resolved_dir = ws.resolve_dir(self.app_data());
        if let Some(scope) = &self.inner.disposable {
            if let Err(e) = scope.validate_workspace(&resolved_dir) {
                self.set_boot_failure(&ws.id, BootFailure::terminal(e.to_string()));
                return;
            }
        }
        let created = lucidos_home::ensure_storage_root(&resolved_dir)
            .and_then(|()| std::fs::create_dir_all(resolved_dir.join("data")));
        if let Err(e) = created {
            lucidos_gateway_base::log_legacy!("[Gateway] {} create dir failed: {}", ws.id, e);
        }

        let stack = match self.provision_and_start(&ws, &resolved_dir, start).await {
            Ok((pg, engine, health)) => StackRuntime {
                ws: ws.clone(),
                resolved_dir,
                pg,
                engine,
                // Somebody asked for this workspace to be running, so the
                // gateway owns keeping it that way. That holds for an engine it
                // re-adopted here too: those are its own children.
                keeper: EngineKeeper::Gateway,
                health,
                restart_attempts: 0,
                health_misses: 0,
                last_spawn: Some(Instant::now()),
                last_error: None,
                last_unread: None,
                last_successful_backup: None,
                row_subscription: Default::default(),
            },
            Err(e) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] workspace '{}' failed to start: {}",
                    ws.id,
                    e
                );
                // This was attempt 1 of the budget.
                let attempts = 1;
                let latch = self.record_provision_failure(&ws.id, &e, attempts)
                    == ProvisionFailureAction::Latch;
                StackRuntime {
                    ws: ws.clone(),
                    resolved_dir,
                    pg: PgHandle::External,
                    engine: None,
                    keeper: EngineKeeper::Gateway,
                    // A retryable failure must stay OUT of `Unhealthy`: the
                    // supervisor skips an unhealthy stack entirely, so that state
                    // is the latch, not merely a label.
                    health: if latch && self.snapshot_first_boot(&ws.id).is_none() {
                        Health::Unhealthy
                    } else {
                        Health::Booting
                    },
                    restart_attempts: if latch { RESTART_CAP } else { attempts },
                    health_misses: 0,
                    // Dates the attempt either way, so the first retry waits out
                    // a full backoff instead of firing on the next 2s tick.
                    last_spawn: Some(Instant::now()),
                    last_error: Some(e.message),
                    last_unread: None,
                    last_successful_backup: None,
                    row_subscription: Default::default(),
                }
            }
        };

        self.set_route(&ws.id, self.engine_address_of(&ws));
        self.install_stack(&ws.id, stack).await;
        lucidos_gateway_base::log_legacy!("[Gateway] workspace '{}' engine on :{}", ws.id, ws.port);
    }

    /// Put a stack in the map under `id`, tearing down whatever engine that slot
    /// already held.
    ///
    /// Dropping a `StackRuntime` neither stops nor reaps its engine, because
    /// `std::process::Child` does neither on drop. A displaced engine would keep
    /// running on the port of the one just spawned AND become an unreapable
    /// zombie when it exits. No caller reaches this with an occupied slot today,
    /// which is why the guarantee belongs here rather than in each caller.
    ///
    /// The map lock is released before the stack lock, the ordering every other
    /// map-then-stack site uses (the supervisor holds stack then map).
    async fn install_stack(&self, id: &str, stack: StackRuntime) {
        // An engine is running here again, so any stop on record is spent.
        self.clear_stop(id);
        let displaced = self
            .inner
            .stacks
            .lock()
            .await
            .insert(id.to_string(), Arc::new(AsyncMutex::new(stack)));
        if let Some(old) = displaced {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] '{}' already had a running stack, stopping the displaced engine",
                id
            );
            stop_engine_process(&mut *old.lock().await);
        }
    }

    /// Record a failed provisioning attempt for `id` and report whether the
    /// workspace must now latch. Shared by the FIRST attempt ([`Self::bring_up`])
    /// and every retry ([`Self::respawn_stack`]), so the two cannot drift into
    /// classifying or narrating the same failure differently.
    ///
    /// `attempts` is how many bring-up attempts have been made since the stack
    /// was last healthy, this one included.
    fn record_provision_failure(
        &self,
        id: &str,
        e: &ProvisionError,
        attempts: u32,
    ) -> ProvisionFailureAction {
        let action = provision_failure_action(e.kind, attempts);
        let retrying = || BootFailure::retrying(&e.message, attempts, RESTART_CAP);
        self.set_boot_failure(
            id,
            match action {
                ProvisionFailureAction::Latch if e.kind == ProvisionErrorKind::Terminal => {
                    BootFailure::terminal(&e.message)
                }
                // The budget is spent on a failure that could have cleared.
                ProvisionFailureAction::Latch => retrying().gave_up(attempts),
                ProvisionFailureAction::Retry => retrying(),
            },
        );
        if action == ProvisionFailureAction::Latch {
            // Nothing more will be attempted, so a phase label would only
            // describe a step that is not running. The failure message is what
            // the splash renders now.
            self.clear_boot_phase(id);
        }
        action
    }

    fn respawn_failure_health(
        &self,
        id: &str,
        failure: &ProvisionError,
        attempts: u32,
        first_boot: bool,
    ) -> Health {
        match self.record_provision_failure(id, failure, attempts) {
            ProvisionFailureAction::Latch if !first_boot => Health::Unhealthy,
            _ => Health::Booting,
        }
    }

    /// Ensure Postgres, then adopt a healthy already-running engine or spawn a
    /// fresh one.
    ///
    /// The error carries a [`ProvisionErrorKind`] so [`Self::bring_up`] can tell
    /// a condition that will clear from one that never will.
    async fn provision_and_start(
        &self,
        ws: &Workspace,
        resolved_dir: &Path,
        start: EngineStart,
    ) -> Result<(PgHandle, Option<std::process::Child>, Health), ProvisionError> {
        // First splash phase: provisioning Postgres can pull or start a
        // container, or run `initdb` on a first-ever open.
        if let Some(scope) = &self.inner.disposable {
            scope
                .validate_workspace(resolved_dir)
                .map_err(|e| ProvisionError::terminal(e.to_string()))?;
        }
        self.start_boot_phase(&ws.id, BootPhase::ProvisioningDatabase);
        // A new boot episode starts with a clean slate, so a stale message
        // cannot outlive the condition it described.
        self.clear_boot_failure(&ws.id);
        let prov = self.ensure_postgres(ws).await?;

        let may_adopt = start == EngineStart::AdoptOrStart && self.inner.disposable.is_none();
        if may_adopt
            && stack::probe_health(
                &EngineAddress::for_workspace(resolved_dir, ws.port),
                resolved_dir,
            )
            .await
                == ProbeOutcome::Healthy
        {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] re-adopting healthy engine for '{}'",
                ws.id
            );
            // Already up — no boot window to narrate, and nothing failed.
            self.clear_boot_phase(&ws.id);
            self.clear_boot_failure(&ws.id);
            // An adopted engine is as running as a spawned one, and the spawn
            // below is what normally publishes. Without this, a gateway that
            // only ever adopts leaves the workspace unresolvable to a
            // cross-workspace caller forever (ADR 0136).
            stack::publish_ports_file(resolved_dir, ws, ws.port, self.engine_scheme());
            return Ok((prov.handle, None, Health::Healthy));
        }

        if may_adopt {
            stack::reclaim_stale_engine(resolved_dir);
        }
        self.update_boot_phase(&ws.id, BootPhase::StartingEngine);
        let child = self
            .spawn_engine_for(ws, resolved_dir, &prov)
            .map_err(spawn_failure)?;
        Ok((prov.handle, Some(child), Health::Booting))
    }

    /// Create a new workspace: reserve a registry entry (id + free port), persist
    /// it, then provision + start the stack. The entry is committed before
    /// provisioning so a provisioning failure leaves a recoverable `Unhealthy`
    /// workspace (retry / delete from the picker) rather than vanishing.
    ///
    /// New workspaces get `autostart = true`: the always-on service only keeps
    /// its promise (triggers, scheduled tasks, push) for a workspace whose
    /// engine is up. The picker toggle turns it off per workspace. This and
    /// [`Self::create_agent_workspace`] share the one *create* path, and
    /// [`Self::restore_workspace`] is the other way an entry is born.
    ///
    /// Refuses a display name another workspace already carries, because two
    /// rows the user cannot tell apart is not a state worth creating. The
    /// ADDRESS may still be taken while the name is free, and that one is
    /// suffixed rather than refused.
    pub async fn create_workspace(&self, name: &str) -> Result<WorkspaceStatus, ApiError> {
        self.provision_new_workspace(name, None, |ws| ws).await
    }

    /// The workspace broker's create. The address is exactly the one asked
    /// for, so a taken slug is refused rather than suffixed: the owner approved
    /// that address. The entry is stamped as agent-made.
    pub async fn create_agent_workspace(
        &self,
        name: &str,
        slug: &str,
        autostart: bool,
        created_by: registry::CreatedBy,
    ) -> Result<WorkspaceStatus, ApiError> {
        self.provision_new_workspace(name, Some(slug), |ws| ws.agent_made(autostart, created_by))
            .await
    }

    /// `exact_slug: None` suffixes a taken address; `Some` refuses it.
    async fn provision_new_workspace(
        &self,
        name: &str,
        exact_slug: Option<&str>,
        shape: impl FnOnce(Workspace) -> Workspace,
    ) -> Result<WorkspaceStatus, ApiError> {
        let _review = self.cleanup_review_mutation();
        let _publication = self
            .resource_publication_lock()
            .map_err(ApiError::unchanged)?;
        let ws = self.reserve_new_workspace(name, exact_slug, shape)?;

        self.bring_up(ws.clone()).await;
        // Clone the Arc out and drop the map lock before locking the stack. The
        // supervisor holds stack then map, so the reverse order here would
        // deadlock (same ordering as restart, stop and delete).
        let stack = self.inner.stacks.lock().await.get(&ws.id).cloned();
        let status = match stack {
            Some(s) => s.lock().await.status(),
            None => WorkspaceStatus::without_engine(
                &ws,
                ws.resolve_dir(self.app_data()),
                Health::Unhealthy,
                Some("stack missing after create".to_string()),
            ),
        };
        Ok(status)
    }

    /// Commit the registry entry a create provisions. Callers hold the
    /// publication lock.
    pub(crate) fn reserve_new_workspace(
        &self,
        name: &str,
        exact_slug: Option<&str>,
        shape: impl FnOnce(Workspace) -> Workspace,
    ) -> Result<Workspace, ApiError> {
        let mut reg = self.inner.registry.lock().unwrap();
        if let Some(existing) = reg.find_by_display_name(name, None) {
            return Err(ApiError::conflict(name_taken_message(&existing.name)).unchanged());
        }
        // A restore in flight has reserved its name for minutes without a
        // registry entry to show for it: see `restore_reserved_name`.
        if names_match(&self.restore_reserved_name(), name) {
            return Err(ApiError::conflict(name_being_restored_message(name)).unchanged());
        }
        let id = match exact_slug {
            None => registry::unique_slug(&registry::slugify(name), &|s| reg.contains(s)),
            Some(slug) if !registry::is_valid_id(slug) => {
                return Err(ApiError::bad_request(format!(
                    "'{slug}' is not a workspace address: use lowercase letters, digits \
                     and single hyphens"
                ))
                .unchanged());
            }
            Some(slug) if reg.contains(slug) => {
                return Err(ApiError::conflict(format!(
                    "the address '{slug}' is taken by another workspace"
                ))
                .unchanged());
            }
            Some(slug) => slug.to_string(),
        };
        refuse_an_id_postgres_would_truncate(name, &id).map_err(ApiError::unchanged)?;
        if let Some(message) = self.cleanup_failure(&id) {
            return Err(ApiError::conflict(message).unchanged());
        }
        lucidos_gateway_storage::workspace_storage::require_unreserved_archive_address(
            self.app_data(),
            &id,
            None,
        )
        .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?;
        let port = reg
            .allocate_port()
            .map_err(|e| ApiError::internal(e.to_string()).unchanged())?;
        let mut ws = shape(Workspace::new(id, name.to_string(), port));
        let directory = self
            .allocate_workspace_directory(&ws.id, &reg)
            .map_err(|e| ApiError::internal(e.to_string()).unchanged())?;
        if let Err(e) = directory
            .record(&mut ws, &self.inner.gateway_id)
            .and_then(|()| reg.add_and_save(ws.clone(), &self.inner.storage.registry_path))
        {
            directory.cleanup();
            return Err(ApiError::internal(e.to_string()).unchanged());
        }
        Ok(ws)
    }

    fn allocate_workspace_directory(
        &self,
        id: &str,
        registry: &Registry,
    ) -> Result<lucidos_gateway_storage::workspace_storage::AllocatedDirectory, BoxError> {
        let root = lucidos_gateway_storage::workspace_storage::prepare_root(
            &self.inner.storage.workspaces_root,
            self.app_data(),
            self.inner.storage.relocated_private.as_deref(),
        )?;
        if !self.inner.storage.registry_path.try_exists()? {
            registry.save(&self.inner.storage.registry_path)?;
        }
        let peers = self.storage_peer_paths()?;
        let resources = lucidos_gateway_storage::cleanup::registered_resources(
            &registry.workspaces,
            self.app_data(),
            &peers,
        )?;
        let reserved = resources.reserved_children(&root)?;
        lucidos_gateway_storage::workspace_storage::mark_install(self.app_data())?;
        lucidos_gateway_storage::workspace_storage::AllocatedDirectory::allocate(
            &root, id, &reserved,
        )
    }

    pub(crate) fn peer_registries(
        &self,
    ) -> Result<lucidos_gateway_storage::workspace_storage::PeerRegistries, BoxError> {
        lucidos_gateway_storage::workspace_storage::peer_registries(
            self.app_data(),
            self.install_inventory(),
        )
    }

    pub(crate) fn storage_peer_paths(&self) -> Result<Vec<PathBuf>, BoxError> {
        Ok(self.peer_registries()?.present)
    }

    fn recover_archive_storage(&self) -> Result<(), BoxError> {
        let _publication =
            cleanup_actions::ResourcePublicationLock::acquire(&self.inner.storage.snapshot_home)?;
        lucidos_gateway_storage::workspace_storage::recover_archive_restore(
            self.app_data(),
            &self.inner.storage.workspaces_root,
            &self.inner.registry.lock().unwrap(),
            &self.inner.gateway_id,
        )
    }

    /// Register a workspace directory that ALREADY EXISTS, without provisioning
    /// anything and without starting an engine.
    ///
    /// The sibling of [`Self::create_workspace`], for a directory somebody else
    /// owns: the context-mode eval's arms, or a tree copied off another machine.
    /// `create` provisions a new workspace directory and slugs a display
    /// name. This one takes the directory as given and slugs its basename, the
    /// name a caller already addresses it by.
    ///
    /// **Registration only.** No engine spawned, no Postgres provisioned, no
    /// byte written inside `dir`. The caller boots on the returned port, and
    /// [`Self::adopt_running_engines`] picks that engine up on the next
    /// supervise tick: from then on the workspace is healthy in the picker,
    /// proxied, stoppable and restartable like any other. A caller that boots
    /// nothing leaves a listed, stopped workspace that lazy-starts on open.
    ///
    /// Idempotent for the same path, and never a silent repoint. See
    /// [`address_points_elsewhere_message`] for what a mismatch means.
    ///
    /// `port` is for a caller that allocates ports itself, the dev launcher. It
    /// may move a stopped workspace, never a running one, and never onto a port
    /// another entry holds. That is how the launcher registers without writing
    /// `workspaces.json` behind this gateway.
    pub async fn adopt_workspace_with_cleanup(
        &self,
        dir: &Path,
        name: Option<&str>,
        autostart: Option<bool>,
        port: Option<u16>,
        cleanup: &registry::CleanupRegistration,
        device: bool,
    ) -> Result<(Workspace, Option<String>), ApiError> {
        let _review = self.cleanup_review_mutation();
        let mut owner_token = None;
        if port == Some(0) {
            return Err(ApiError::bad_request(
                "port 0 is not a port an engine can bind",
            ));
        }
        if !dir.is_absolute() {
            return Err(ApiError::bad_request(format!(
                "'{}' is not an absolute path. Adoption registers a directory as it is, so \
                 there is no base to resolve a relative one against.",
                dir.display()
            )));
        }
        let meta = std::fs::metadata(dir)
            .map_err(|e| ApiError::bad_request(format!("cannot read '{}': {e}", dir.display())))?;
        if !meta.is_dir() {
            return Err(ApiError::bad_request(format!(
                "'{}' is not a directory",
                dir.display()
            )));
        }
        // The registry stores `dir` as a `String`, so a path that is not UTF-8
        // has no faithful representation. Refuse rather than store the lossy
        // form, which resolves somewhere else and has `bring_up` create that
        // somewhere else. Today's only caller hands over a path parsed from a
        // JSON string, so this cannot fire through the endpoint. It is here
        // because the signature takes a `&Path` and a later caller may not.
        let dir_text = dir.to_str().ok_or_else(|| {
            ApiError::bad_request(format!(
                "'{}' is not valid UTF-8, and the registry can only store a path it can \
                 write as text",
                dir.display()
            ))
        })?;
        let basename = dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ApiError::bad_request("the path has no final component to name it"))?;
        let id = registry::slugify(basename);
        if !registry::is_valid_id(&id) {
            return Err(ApiError::bad_request(format!(
                "'{basename}' does not name a workspace address: it slugifies to '{id}', which \
                 is not a valid one"
            )));
        }
        // Serialize origin changes with delete authorization through completion.
        let _operation = self.workspace_operation(&id).await;
        let _publication = self.resource_publication_lock()?;
        if let Some(message) = workspace_relocation::blocked(self.app_data(), &id) {
            return Err(ApiError::conflict(message));
        }
        lucidos_gateway_storage::workspace_storage::require_unreserved_archive_address(
            self.app_data(),
            &id,
            Some(dir),
        )
        .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?;
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        // Once every refusal has passed, and before the registry changes, so a
        // refused adopt leaves the directory as it found it.
        let make_storage_root = || {
            lucidos_home::ensure_storage_root(dir).map_err(|e| ApiError::bad_request(e.to_string()))
        };

        let ws = {
            // Held across the registry write, in the adopt pass's order. So no
            // engine can start on the old port while this moves it.
            let stacks = self.inner.stacks.lock().await;
            let starting = self.inner.starting.lock().await;
            let mut reg = self.inner.registry.lock().unwrap();
            if let Some(port) = port {
                if let Some(holder) = reg.workspaces.iter().find(|w| w.id != id && w.port == port) {
                    return Err(ApiError::conflict(format!(
                        "port {port} belongs to workspace '{}'",
                        holder.id
                    )));
                }
            }
            // The name first, new entry or not, so the refusal is the sentence
            // create gives. `except_id` lets a re-adopt pass its own name back.
            if let Some(name) = name {
                if let Some(existing) = reg.find_by_display_name(name, Some(&id)) {
                    return Err(ApiError::conflict(name_taken_message(&existing.name)));
                }
                if names_match(&self.restore_reserved_name(), name) {
                    return Err(ApiError::conflict(name_being_restored_message(name)));
                }
            }
            if reg.get(&id).is_some()
                && !device
                && (cleanup
                    .origin
                    .is_some_and(|o| o != registry::WorkspaceOrigin::User)
                    || cleanup.ephemeral.is_some()
                    || cleanup.expires_at.is_some())
            {
                return Err(ApiError::forbidden(
                    "only a paired device may lower workspace protection",
                ));
            }
            let entry = match reg.get(&id) {
                Some(existing) => {
                    let registered = existing.resolve_dir(self.app_data());
                    if !same_path(&registered, dir) {
                        return Err(ApiError::conflict(address_points_elsewhere_message(
                            &id,
                            &registered,
                            dir,
                        )));
                    }
                    // Same place, so update in place. `dir` stays, since what is
                    // stored already resolves here. The port moves only when no
                    // engine runs or is starting: moving it under one strands it.
                    if let Some(port) = port.filter(|p| *p != existing.port) {
                        if stacks.contains_key(&id) || starting.contains(&id) {
                            return Err(ApiError::conflict(format!(
                                "'{id}' is running on port {}, so it cannot move to port \
                                 {port}. Stop it first.",
                                existing.port
                            )));
                        }
                    }
                    make_storage_root()?;
                    let entry = reg.get_mut(&id).expect("just found");
                    if let Some(port) = port {
                        entry.port = port;
                    }
                    if let Some(name) = name {
                        entry.name = name.to_string();
                    }
                    if let Some(autostart) = autostart {
                        entry.autostart = autostart;
                    }
                    if let Some(origin) = cleanup.origin {
                        entry.cleanup.origin = origin;
                    }
                    if let Some(ephemeral) = cleanup.ephemeral {
                        entry.cleanup.ephemeral = ephemeral;
                    }
                    if let Some(expires_at) = cleanup.expires_at {
                        entry.cleanup.expires_at = Some(expires_at);
                    }
                    if !entry.cleanup.origin.is_machine_made() {
                        entry.cleanup.ephemeral = false;
                        entry.cleanup.expires_at = None;
                        entry.cleanup.owner_token_digest = None;
                    }
                    entry.clone()
                }
                None => {
                    refuse_an_id_postgres_would_truncate(basename, &id)?;
                    let port = match port {
                        Some(port) => port,
                        None => reg
                            .allocate_port()
                            .map_err(|e| ApiError::internal(e.to_string()))?,
                    };
                    let origin = cleanup.origin.unwrap_or_default();
                    let ephemeral = cleanup.ephemeral.unwrap_or(false);
                    if ephemeral && !origin.is_machine_made() {
                        return Err(ApiError::bad_request(
                            "user and unknown workspaces cannot be ephemeral",
                        ));
                    }
                    let owner_token_digest = if ephemeral {
                        let token = auth::mint_credential()
                            .map_err(|e| ApiError::internal(e.to_string()))?;
                        let digest = auth::digest(&token);
                        owner_token = Some(token);
                        Some(digest)
                    } else {
                        None
                    };
                    make_storage_root()?;
                    let entry = Workspace {
                        id: id.clone(),
                        name: name.unwrap_or(basename).to_string(),
                        dir: dir_text.to_string(),
                        port,
                        database_url: None,
                        cleanup: registry::WorkspaceCleanup {
                            origin,
                            ephemeral,
                            expires_at: cleanup.expires_at,
                            owner_token_digest,
                            ..Default::default()
                        },
                        autostart: autostart.unwrap_or(false),
                    };
                    reg.add(entry.clone())
                        .map_err(|e| ApiError::internal(e.to_string()))?;
                    entry
                }
            };
            // Saved while the lock is still held, as create, rename and
            // autostart all do. Release it first and a concurrent delete lands
            // between the two. This call would then persist a registry without
            // the entry it is about to report as adopted.
            reg.save(&self.inner.storage.registry_path)
                .map_err(|e| ApiError::internal(e.to_string()))?;
            entry
        };
        // Keep a running stack's copy in sync, the way rename and autostart do.
        // A no-op unless the caller adopted a workspace already running here.
        let stack = self.inner.stacks.lock().await.get(&ws.id).cloned();
        if let Some(stack) = stack {
            let mut s = stack.lock().await;
            s.ws.name = ws.name.clone();
            s.ws.autostart = ws.autostart;
            s.ws.cleanup = ws.cleanup.clone();
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] adopted '{}' at {} on port {} (autostart {}, no engine started)",
            ws.id,
            dir.display(),
            ws.port,
            ws.autostart
        );
        Ok((ws, owner_token))
    }

    /// Current restore-flow state, for the picker's poll.
    pub fn restore_status(&self) -> RestoreStatus {
        let Ok(st) = self.inner.restore.read() else {
            return RestoreStatus::Idle;
        };
        if let Some(running) = &st.running {
            return RestoreStatus::Running {
                id: running.id.clone(),
                name: running.name.clone(),
                phase: running.phase.clone(),
            };
        }
        st.unread
            .last()
            .map_or(RestoreStatus::Idle, RestoreResult::status)
    }

    /// Dismiss the unread result that matches the banner the picker saw.
    pub fn clear_restore_status(&self, result_id: &str) -> Result<(), ApiError> {
        let mut st = self
            .inner
            .restore
            .write()
            .map_err(|_| ApiError::internal("restore state poisoned"))?;
        if st.running.is_some() {
            return Err(ApiError::conflict("A restore is in progress"));
        }
        let Some(index) = st
            .unread
            .iter()
            .position(|result| result.result_id == result_id)
        else {
            return Ok(());
        };
        let mut remaining = st.unread.clone();
        remaining.remove(index);
        PickerRestore::save(self.app_data(), &remaining)?;
        st.unread = remaining;
        Ok(())
    }

    /// The display name an in-flight restore has reserved, if any.
    ///
    /// A restore holds its name from acceptance until its registry entry is
    /// committed, which is minutes later. For that whole window the name is
    /// nowhere in the registry. Create and rename must consult this too, or
    /// they hand out a name the restore is about to commit. `Registry::add`
    /// does not catch that, because it checks ids only.
    ///
    /// Callers hold the registry lock across this read, which is what makes the
    /// pair atomic. Lock order is always registry then restore.
    fn restore_reserved_name(&self) -> Option<String> {
        self.inner
            .restore
            .read()
            .ok()?
            .running
            .as_ref()
            .map(|running| running.name.clone())
    }

    /// Update the phase of an in-flight restore.
    fn set_restore_phase(&self, phase: &str) {
        if let Ok(mut st) = self.inner.restore.write() {
            if let Some(running) = &mut st.running {
                running.phase = phase.to_string();
            }
        }
    }

    fn finish_picker_restore(&self, outcome: Result<Vec<String>, String>) {
        let Ok(mut st) = self.inner.restore.write() else {
            return;
        };
        let Some(RunningRestore {
            result_id,
            id,
            name,
            ..
        }) = st.running.take()
        else {
            return;
        };
        if let Err(error) = &outcome {
            lucidos_gateway_base::log_legacy!("[Gateway] restore '{id}' failed: {error}");
        }
        st.unread.push(RestoreResult {
            result_id,
            id,
            name,
            outcome,
        });
        if let Err(error) = PickerRestore::save(self.app_data(), &st.unread) {
            lucidos_gateway_base::log_legacy!("[Gateway] {error:?}");
            let warning = "The gateway could not save this restore result for its next launch.";
            if let Some(result) = st.unread.last_mut() {
                match &mut result.outcome {
                    Ok(warnings) => warnings.push(warning.into()),
                    Err(error) => {
                        error.push(' ');
                        error.push_str(warning);
                    }
                }
            }
        }
    }

    /// Begin restoring a local backup archive into a NEW workspace. Validates
    /// synchronously, then spawns the heavy restore in the background and
    /// returns `{id, name}` with a 202. The picker polls
    /// [`Self::restore_status`].
    ///
    /// The registry entry is committed only AFTER the archive is restored into
    /// the dir and database. So a failure before then leaves nothing registered,
    /// and the cleanup removes only what this attempt created, never a
    /// pre-existing workspace.
    ///
    /// The entry it commits auto-starts, like [`Self::create_workspace`]'s, so a
    /// restored workspace resumes its triggers and push at the next login.
    ///
    /// Name and reservation checks run before `take_archive`, so the user can
    /// fix the name and reuse the staged upload (ADR 0810).
    /// A failure saving superseded results discards the claimed archive.
    pub async fn restore_workspace(
        &self,
        archive_filename: &str,
        backup_key: String,
        requested_name: Option<String>,
        take_archive: impl FnOnce() -> Result<PathBuf, ApiError>,
    ) -> Result<(String, String), ApiError> {
        // An explicit name wins, otherwise parse it from the archive filename.
        // A non-archive filename with no explicit name is a 400 telling the
        // picker to ask for one.
        let derived = || registry::parse_workspace_name_from_archive(archive_filename);
        let name = requested_name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(derived)
            .ok_or_else(|| {
                ApiError::bad_request(
                    "Could not determine a workspace name from the file — enter one.",
                )
            })?;

        // Validate the name, reserve the id and port, and CLAIM THE RESTORE
        // SLOT, all while holding the registry lock.
        //
        // The claim belongs inside this critical section, not after it. The
        // registry entry is committed only minutes later, and until then nothing
        // but the claim holds the name, so a rename could take it meanwhile.
        // The claim IS the reservation (see `restore_reserved_name`).
        //
        // Lock order is registry then restore, everywhere, so the two can never
        // deadlock against each other.
        let (id, port, archive_tmp) = {
            let reg = self.inner.registry.lock().unwrap();
            let mut st = self
                .inner
                .restore
                .write()
                .map_err(|_| ApiError::internal("restore state poisoned"))?;
            // Check-and-set the single slot, so two near-simultaneous restores
            // cannot both pass. The control handler's pre-check is a
            // best-effort fast-fail; this is the authoritative gate.
            if st.running.is_some() {
                return Err(ApiError::conflict("A restore is already in progress"));
            }
            // The name first, then the address it derives. A duplicate NAME is
            // the one the user can see, so say that when both are taken.
            if let Some(existing) = reg.find_by_display_name(&name, None) {
                return Err(ApiError::conflict(name_taken_message(&existing.name)));
            }
            let slug = registry::slugify(&name);
            refuse_an_id_postgres_would_truncate(&name, &slug)?;
            if let Some(existing) = reg.get(&slug) {
                return Err(ApiError::conflict(address_taken_message(
                    &slug,
                    &existing.name,
                )));
            }
            let port = reg
                .allocate_port()
                .map_err(|e| ApiError::internal(e.to_string()))?;
            let result_id = lucidos_local_token::mint_hex(16).map_err(|e| {
                ApiError::internal(format!("Could not identify the restore attempt: {e}"))
            })?;
            let archive_tmp = take_archive()?;
            if st.unread.iter().any(|result| result.id == slug) {
                let remaining: Vec<_> = st
                    .unread
                    .iter()
                    .filter(|result| result.id != slug)
                    .cloned()
                    .collect();
                if let Err(error) = PickerRestore::save(self.app_data(), &remaining) {
                    remove_claimed_restore_archive(&archive_tmp);
                    return Err(error);
                }
                st.unread = remaining;
            }
            st.running = Some(RunningRestore {
                result_id,
                id: slug.clone(),
                name: name.clone(),
                phase: "starting".to_string(),
            });
            (slug, port, archive_tmp)
        };

        let ws = Workspace::new(id.clone(), name.clone(), port);
        let me = self.clone();
        tokio::spawn(async move {
            let outcome = me.run_restore(ws, &archive_tmp, &backup_key).await;
            me.finish_picker_restore(outcome);
            remove_claimed_restore_archive(&archive_tmp);
        });

        Ok((id, name))
    }

    /// The heavy restore: provision Postgres ONCE, run the engine
    /// `restore-archive` CLI into that dir and database, then commit the
    /// registry entry and spawn the engine. Cleanup on a pre-commit failure
    /// removes only what this attempt created.
    async fn run_restore(
        &self,
        mut ws: Workspace,
        archive_tmp: &Path,
        backup_key: &str,
    ) -> Result<Vec<String>, String> {
        let _publication = self
            .resource_publication_lock()
            .map_err(|e| format!("{e:?}"))?;
        use lucidos_gateway_storage::workspace_storage as storage;
        storage::require_no_pending_archive_restore(self.app_data()).map_err(|e| e.to_string())?;
        if let Some(message) = self.cleanup_failure(&ws.id) {
            return Err(message.into());
        }
        let directory = self
            .allocate_workspace_directory(&ws.id, &self.inner.registry.lock().unwrap())
            .map_err(|e| e.to_string())?;
        let cleanup = || {
            if directory.cleanup() {
                if let Err(error) = storage::clear_archive_restore(self.app_data()) {
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] could not clear archive restore journal: {error}"
                    );
                }
            }
        };
        if let Err(e) = storage::record_archive_restore(self.app_data(), &ws.id, &directory) {
            cleanup();
            return Err(format!("record archive restore: {e}"));
        }
        let resolved_dir = directory.path().to_path_buf();
        if let Err(e) = std::fs::create_dir(resolved_dir.join("data")) {
            cleanup();
            return Err(format!("create workspace dir: {e}"));
        }

        // Provision Postgres ONCE and reuse its URL for BOTH the CLI restore
        // and the engine server. Re-provisioning would, on the embedded
        // backend, restart the cluster on a new port between the two steps.
        // So spawn the engine directly here rather than calling `bring_up`.
        let provisioned = {
            let _guard = self.inner.storage.pg_lock.lock().await;
            postgres::ensure(
                &self.inner.storage.pg_backend,
                &ws.id,
                &resolved_dir,
                self.app_data(),
                postgres::DatabaseStartup::Restore,
            )
            .await
        };
        let prov = match provisioned {
            Ok(p) => p,
            Err(e) => {
                cleanup();
                return Err(format!("provision postgres: {e}"));
            }
        };

        self.set_restore_phase("restoring");
        let warnings = match self
            .run_restore_cli(
                &resolved_dir,
                RestoreDatabase {
                    url: &prov.database_url,
                    provenance: stack::DatabaseProvenance::of(&prov),
                },
                archive_tmp,
                backup_key,
            )
            .await
        {
            Ok(warnings) => warnings,
            Err(e) => {
                prov.handle.teardown();
                cleanup();
                return Err(e);
            }
        };

        // Before the workspace is registered: a later start on another Docker
        // must know where this data went, even if no engine ever ran on it.
        let published = postgres::record_database(
            &self.inner.storage.pg_backend,
            self.app_data(),
            &ws.id,
            &resolved_dir,
        )
        .and_then(|()| directory.record(&mut ws, &self.inner.gateway_id))
        .and_then(|()| {
            self.inner
                .registry
                .lock()
                .unwrap()
                .add_and_save(ws.clone(), &self.inner.storage.registry_path)
        });
        if let Err(e) = published {
            prov.handle.teardown();
            cleanup();
            return Err(format!("register workspace: {e}"));
        }
        if let Err(error) = std::fs::File::open(
            self.inner
                .storage
                .registry_path
                .parent()
                .expect("registry parent"),
        )
        .and_then(|file| file.sync_all())
        .map_err(BoxError::from)
        .and_then(|()| storage::clear_archive_restore(self.app_data()))
        {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not finish archive restore publication: {error}"
            );
        }

        // Spawn the engine on the already-restored database. Its construction
        // runs migrations, upgrading an older-schema restore. A spawn failure
        // here is not fatal: the workspace is registered and restored, so the
        // picker lists it and an Open lazy-starts it. Never tear down the
        // user's just-restored data.
        stack::reclaim_stale_engine(&resolved_dir);
        self.start_boot_phase(&ws.id, BootPhase::StartingEngine);
        match self.spawn_engine_for(&ws, &resolved_dir, &prov) {
            Ok(child) => {
                let stack = StackRuntime {
                    ws: ws.clone(),
                    resolved_dir,
                    pg: prov.handle,
                    engine: Some(child),
                    keeper: EngineKeeper::Gateway,
                    health: Health::Booting,
                    restart_attempts: 0,
                    health_misses: 0,
                    last_spawn: Some(Instant::now()),
                    last_error: None,
                    last_unread: None,
                    last_successful_backup: None,
                    row_subscription: Default::default(),
                };
                self.set_route(&ws.id, self.engine_address_of(&ws));
                self.install_stack(&ws.id, stack).await;
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] restored '{}' engine on :{}",
                    ws.id,
                    ws.port
                );
            }
            Err(e) => {
                self.clear_boot_phase(&ws.id);
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] restored '{}' but engine spawn failed ({}) — left registered (stopped)",
                    ws.id,
                    e
                );
            }
        }
        Ok(warnings)
    }

    /// Shell out to `lucidos-engine restore-archive` to decrypt, unpack and
    /// pg_restore the archive. The database URL goes via env, out of argv. The
    /// key goes on standard input. Stdout `LUCIDOS_RESTORE_PHASE=<phase>:<pct>` lines drive the
    /// picker's phase, and `LUCIDOS_RESTORE_WARNING=<text>` lines come back as
    /// warnings. The tail of stderr is the failure message.
    async fn run_restore_cli(
        &self,
        ws_dir: &Path,
        database: RestoreDatabase<'_>,
        archive_tmp: &Path,
        backup_key: &str,
    ) -> Result<Vec<String>, String> {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let mut command = tokio::process::Command::new(&self.inner.engine_bin);
        database.provenance.hand_to(command.as_std_mut());
        let mut child = command
            .arg("restore-archive")
            .arg("--file")
            .arg(archive_tmp)
            .arg("--workspace-dir")
            .arg(ws_dir)
            .env("DATABASE_URL", database.url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn restore-archive: {e}"))?;

        // An engine that refuses early closes its input. Its own message then
        // says more than this write error, so the exit below reports it.
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(format!("{backup_key}\n").as_bytes()).await {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] could not hand the restore its key: {e}"
                );
            }
        }

        // Stream stdout for coarse phase updates and the warnings.
        let stdout_reader = child.stdout.take().map(|stdout| {
            let me = self.clone();
            tokio::spawn(async move {
                let mut warnings = Vec::new();
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(rest) = line.strip_prefix("LUCIDOS_RESTORE_PHASE=") {
                        let phase = rest.split(':').next().unwrap_or(rest);
                        me.set_restore_phase(phase);
                    } else if let Some(warning) = line.strip_prefix("LUCIDOS_RESTORE_WARNING=") {
                        warnings.push(warning.to_string());
                    }
                }
                warnings
            })
        });

        // Collect stderr for the failure message.
        let mut stderr_buf = String::new();
        if let Some(mut serr) = child.stderr.take() {
            let _ = serr.read_to_string(&mut stderr_buf).await;
        }

        let status = child
            .wait()
            .await
            .map_err(|e| format!("wait restore-archive: {e}"))?;
        if !status.success() {
            let tail: Vec<&str> = stderr_buf.lines().rev().take(5).collect();
            let msg: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
            return Err(if msg.trim().is_empty() {
                format!("restore failed ({status})")
            } else {
                msg
            });
        }
        // The restore succeeded, so a lost reader is a warning, never a failure
        // that would clean the restored workspace away.
        Ok(match stdout_reader {
            Some(reader) => reader
                .await
                .unwrap_or_else(|e| vec![format!("The restore's warnings could not be read: {e}")]),
            None => Vec::new(),
        })
    }

    async fn ensure_postgres(
        &self,
        ws: &Workspace,
    ) -> Result<postgres::Provisioned, ProvisionError> {
        #[cfg(test)]
        if self.inner.snapshot_test.lock().unwrap().is_some() {
            return Err(ProvisionError::transient("fixture provisioning failed"));
        }
        let _guard = self.inner.storage.pg_lock.lock().await;
        postgres::ensure(
            &self.inner.storage.pg_backend,
            &ws.id,
            &ws.resolve_dir(self.app_data()),
            self.app_data(),
            postgres::DatabaseStartup::Open {
                legacy_url: ws.database_url.as_deref(),
            },
        )
        .await
    }

    async fn drop_removed_postgres(
        &self,
        ws: &Workspace,
        folder: &std::path::Path,
    ) -> Result<(), BoxError> {
        let _guard = self.inner.storage.pg_lock.lock().await;
        let backend = &self.inner.storage.pg_backend;
        postgres::drop_removed_database(backend, &ws.id, folder, self.app_data()).await
    }

    /// Rename edits the display name only, in the registry and the runtime. No
    /// dir move, database reconnect, or port change.
    ///
    /// Refuses a name another workspace already carries, so a rename cannot
    /// produce the pair of identical-looking rows that create and restore
    /// refuse. Renaming a workspace to what it is already called, or a case
    /// edit of that, is not a collision with itself.
    pub async fn rename_workspace(&self, id: &str, name: &str) -> Result<(), ApiError> {
        {
            let mut reg = self.inner.registry.lock().unwrap();
            if let Some(existing) = reg.find_by_display_name(name, Some(id)) {
                return Err(ApiError::conflict(name_taken_message(&existing.name)).unchanged());
            }
            if names_match(&self.restore_reserved_name(), name) {
                return Err(ApiError::conflict(name_being_restored_message(name)).unchanged());
            }
            let ws = reg.get_mut(id).ok_or_else(|| {
                ApiError::bad_request(format!("workspace '{id}' not found")).unchanged()
            })?;
            ws.name = name.to_string();
            reg.save(&self.inner.storage.registry_path)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        // Map lock released before the stack lock, as everywhere else here.
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        if let Some(stack) = stack {
            stack.lock().await.ws.name = name.to_string();
        }
        lucidos_gateway_base::log_legacy!("[Gateway] renamed '{}' -> '{}'", id, name);
        Ok(())
    }

    /// Start or restart one workspace. An existing stack is respawned onto the
    /// rebuilt binary, which is the Apply case; otherwise the registry entry is
    /// brought up. When a newer gateway is on disk, the gateway re-execs onto
    /// it first and the new image does the respawn (ADR 0461).
    ///
    /// `requested_by` is the device id the picker sent, and `None` for every
    /// caller that is not a person clicking. Present, it is handed to the engine
    /// just before the signal so its in-flight threads settle as a user restart
    /// rather than a crash. See [`crate::stack::notify_restart_intent`].
    pub async fn restart_workspace(
        &self,
        id: &str,
        requested_by: Option<&str>,
    ) -> Result<(), BoxError> {
        let restarted = self
            .restart_running(&[id], requested_by, |_| std::future::ready(true))
            .await
            .pop();
        if restarted.map(|(_, outcome)| outcome).transpose()? == Some(true) {
            return Ok(());
        }
        if !self.inner.registry.lock().unwrap().contains(id) {
            return Err(format!("workspace '{id}' not found").into());
        }
        let moves_first = self.gateway_moves_first().await;
        self.start_stopped(id, moves_first).await;
        Ok(())
    }

    /// Start a stopped workspace. When the gateway moves first, the new image
    /// starts it, so its engine comes from the new gateway (ADR 0461).
    async fn start_stopped(&self, id: &str, moves_first: bool) {
        if moves_first {
            match self.reload_gateway_for(|scheduled| {
                scheduled.merge([(id.to_string(), Handover::Start)]);
            }) {
                Ok(()) => return,
                Err(e) => lucidos_gateway_base::log_legacy!(
                    "[Gateway] starting on the current image: {e}"
                ),
            }
        }
        // Route through the guarded `lazy_start` so a concurrent
        // proxy-hit lazy-start cannot double-spawn the engine.
        self.lazy_start(id).await;
    }

    /// Restart each of `ids` that is running and `still_wanted`, and leave the
    /// rest alone (`Ok(false)`). Each check holds the workspace's operation
    /// lock through its restart. A Stop or Switch that lands first is never
    /// undone or repeated.
    ///
    /// On this image each workspace restarts and lets go before the next. When
    /// the gateway moves first, every workspace goes to the new image in one
    /// hand-over, so a slow intent cannot leave one behind the exec.
    pub async fn restart_running<F, Fut>(
        &self,
        ids: &[&str],
        requested_by: Option<&str>,
        still_wanted: F,
    ) -> Vec<(String, Result<bool, BoxError>)>
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let requested_at_ms = restart_timestamp_ms();
        let mut outcomes = Vec::with_capacity(ids.len());
        let mut moves_first = None;
        let mut handover = Vec::with_capacity(ids.len());
        for &id in ids {
            let operation = self.workspace_operation(id).await;
            if self.snapshot_restore_blocks(id) {
                outcomes.push((id.to_string(), Err("workspace_restoring".into())));
                continue;
            }
            let Some(stack) = self.inner.stacks.lock().await.get(id).cloned() else {
                outcomes.push((id.to_string(), Ok(false)));
                continue;
            };
            if !still_wanted(id.to_string()).await {
                outcomes.push((id.to_string(), Ok(false)));
                continue;
            }
            let mut s = stack.lock_owned().await;
            if self.reload_owns_respawn(id) {
                outcomes.push((id.to_string(), Ok(true)));
                continue;
            }
            // BEFORE the respawn, whose first act is to signal the engine.
            // Awaited rather than spawned: the actor must be stashed by the
            // time the engine reaches its shutdown handler, and losing that
            // race gives the teardown a crash-shaped attribution.
            self.notify_restart_intent(&s, requested_by).await;
            let moves_first = match moves_first {
                Some(known) => known,
                None => *moves_first.insert(self.gateway_moves_first().await),
            };
            {
                let mut spans = self.inner.restart_spans.lock().unwrap();
                spans
                    .entry(id.to_owned())
                    .or_insert_with(|| GatewayRestartSpan {
                        requested_at_ms,
                        ..GatewayRestartSpan::default()
                    });
            }
            if moves_first {
                handover.push((id.to_string(), operation, s));
            } else {
                self.respawn_requested(&mut s, &operation).await;
                outcomes.push((id.to_string(), Ok(true)));
            }
        }
        if handover.is_empty() {
            return outcomes;
        }
        match self.reload_gateway_for(|scheduled| {
            for (id, _, s) in &mut handover {
                let drain = stop_engine_process(s);
                if let Some(span) = self.inner.restart_spans.lock().unwrap().get_mut(id) {
                    span.sigusr1_at_ms = drain.sigusr1_at_ms;
                    span.reload_scheduled_at_ms = Some(restart_timestamp_ms());
                }
                self.record_stop(id);
                scheduled.respawn(id, drain);
            }
        }) {
            Ok(()) => outcomes.extend(handover.into_iter().map(|(id, ..)| (id, Ok(true)))),
            Err(e) => {
                lucidos_gateway_base::log_legacy!("[Gateway] restarting on the current image: {e}");
                for (id, operation, mut s) in handover {
                    self.respawn_requested(&mut s, &operation).await;
                    outcomes.push((id, Ok(true)));
                }
            }
        }
        outcomes
    }

    /// The re-exec path can forward the response timing to the new engine.
    /// Same-image restarts already spawned by the time the handler returns.
    pub(crate) fn note_restart_accepted(&self, id: &str, accepted_at_ms: i64) {
        if let Some(span) = self.inner.restart_spans.lock().unwrap().get_mut(id) {
            if span.reload_scheduled_at_ms.is_some() {
                span.accepted_at_ms = Some(accepted_at_ms);
            }
        }
    }

    /// Start a registered workspace that is not running, and return at once: the
    /// caller's health poll sees the engine come up. A running workspace is a
    /// no-op. That is the difference from [`Self::restart_workspace`], whose
    /// respawn would interrupt the threads of an engine another window started a
    /// moment earlier.
    ///
    /// A slug this gateway does not know is a 404, as for [`Self::stop_workspace`].
    pub fn start_workspace(&self, id: &str) -> Result<(), ApiError> {
        if self.snapshot_restore_blocks(id) {
            return Err(ApiError::conflict("workspace_restoring").unchanged());
        }
        if !self.inner.registry.lock().unwrap().contains(id) {
            return Err(ApiError::not_found(format!("workspace '{id}' not found")).unchanged());
        }
        let state = self.clone();
        let id = id.to_string();
        tokio::spawn(async move { state.lazy_start(&id).await });
        Ok(())
    }

    /// Stop one workspace's engine and drop its runtime stack, but KEEP its
    /// registry entry: membership is "all ever launched", so it stays listed in
    /// the picker as stopped. Dropping the stack is also what makes the
    /// supervisor stop respawning the engine. Postgres is left untouched.
    ///
    /// `requested_by` carries the picker's device id when a person clicked
    /// Stop, and is `None` for every other caller. Same contract as
    /// [`Self::restart_workspace`]: a named device makes the engine's in-flight
    /// threads settle as a deliberate pause rather than a crash.
    ///
    /// A slug this gateway does not know is a 404, not a silent success.
    /// Several gateways run on one machine, each owning its own workspaces, so
    /// the answer is how a caller learns it reached the wrong one. Stopping a
    /// KNOWN workspace that is not running stays a 202, which keeps the call
    /// idempotent.
    pub async fn stop_workspace(
        &self,
        id: &str,
        requested_by: Option<&str>,
    ) -> Result<(), ApiError> {
        let _operation = self.workspace_operation(id).await;
        if self.snapshot_restore_blocks(id) {
            return Err(ApiError::conflict("workspace_restoring").unchanged());
        }
        self.stop_for_snapshot(id, requested_by).await
    }

    async fn stop_for_snapshot(
        &self,
        id: &str,
        requested_by: Option<&str>,
    ) -> Result<(), ApiError> {
        if !self.inner.registry.lock().unwrap().contains(id) {
            return Err(ApiError::not_found(format!("workspace '{id}' not found")).unchanged());
        }
        // A Stop that wins against a scheduled reload takes this workspace out
        // of the hand-over, or the new image would start it again.
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        let mut runtime = match &stack {
            Some(stack) => Some(stack.lock().await),
            None => None,
        };
        let mut stacks = self.inner.stacks.lock().await;
        let (handed_over, removed) = {
            let mut scheduled = self.inner.scheduled_reload.lock().unwrap();
            if let Some(scheduled) = scheduled.as_mut() {
                scheduled.cancel(id);
            }
            let handed_over = self.inner.handed_over.lock().unwrap().remove(id);
            self.inner.restart_spans.lock().unwrap().remove(id);
            (handed_over, stacks.remove(id))
        };
        drop(stacks);
        if let Some(s) = runtime.as_deref_mut().filter(|_| removed.is_some()) {
            if self.stop_record(id).is_none() {
                self.notify_restart_intent(s, requested_by).await;
                stop_engine_process(s);
            }
            // A signalled engine keeps answering for its whole graceful drain,
            // so record the stop: without it the next discovery pass re-adopts
            // the engine this call is tearing down.
            self.record_stop(id);
        } else if handed_over {
            // The previous image handed this engine over and this one has not
            // adopted it yet, so signal it through its pidfile.
            let ws = self.inner.registry.lock().unwrap().get(id).cloned();
            if let Some(ws) = ws.filter(|_| self.stop_record(id).is_none()) {
                let key = self.stamp_key(id);
                let signer = key.as_deref().map(|key| (id, key));
                stack::notify_restart_intent(&self.engine_address_of(&ws), signer, requested_by)
                    .await;
                stack::reclaim_stale_engine(&ws.resolve_dir(self.app_data()));
            }
            self.record_stop(id);
        }
        self.clear_runtime_state(id);
        self.badge_events().notify_local();
        lucidos_gateway_base::log_legacy!("[Gateway] stopped '{}' (kept in registry)", id);
        Ok(())
    }

    /// Flip a workspace's `autostart` flag. Registry only: this does NOT start
    /// or stop the engine. Persisted so it survives a gateway restart.
    pub async fn set_autostart(&self, id: &str, enabled: bool) -> Result<(), ApiError> {
        {
            let mut reg = self.inner.registry.lock().unwrap();
            let ws = reg.get_mut(id).ok_or_else(|| {
                ApiError::not_found(format!("workspace '{id}' not found")).unchanged()
            })?;
            ws.autostart = enabled;
            reg.save(&self.inner.storage.registry_path)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        // Keep a running stack's copy in sync so a later respawn carries it.
        // DROP the map lock before locking the stack: the supervisor takes
        // stack then map, so the reverse order here is an AB-BA deadlock.
        let stack = self.inner.stacks.lock().await.get(id).cloned();
        if let Some(stack) = stack {
            stack.lock().await.ws.autostart = enabled;
        }
        lucidos_gateway_base::log_legacy!("[Gateway] '{}' autostart = {}", id, enabled);
        Ok(())
    }

    /// A harness deleting only its own ephemeral registration.
    pub async fn delete_workspace_authorized(
        &self,
        id: &str,
        confirm: Option<&str>,
        owner_token: Option<&str>,
    ) -> Result<(), ApiError> {
        self.delete_workspace_with(
            id,
            DeleteAuthority::OwnerToken {
                confirm,
                owner_token,
            },
        )
        .await
    }

    /// The workspace broker's delete: an agent thread, with the owner's Allow
    /// once spent by its engine, deleting a machine-made workspace only.
    pub async fn delete_machine_made_workspace(
        &self,
        id: &str,
        caller: registry::CreatedBy,
    ) -> Result<(), ApiError> {
        self.delete_workspace_with(id, DeleteAuthority::Agent(caller))
            .await
    }

    async fn delete_workspace_with(
        &self,
        id: &str,
        authority: DeleteAuthority<'_>,
    ) -> Result<(), ApiError> {
        self.delete_workspace_authorized_with_observation(id, authority, |database| async move {
            let backend = self.inner.storage.pg_backend.clone();
            let home = self.app_data().to_owned();
            tokio::task::spawn_blocking(move || {
                postgres::cleanup_database_exists(&backend, &home, &database)
            })
            .await?
        })
        .await
    }

    pub(crate) async fn delete_workspace_authorized_with_observation<F, Fut>(
        &self,
        id: &str,
        authority: DeleteAuthority<'_>,
        mut database_exists: F,
    ) -> Result<(), ApiError>
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = Result<bool, BoxError>>,
    {
        let _review = self.cleanup_review_mutation();
        let _operation = self.workspace_operation(id).await;
        let ws = {
            let reg = self.inner.registry.lock().unwrap();
            reg.get(id)
                .cloned()
                .ok_or_else(|| ApiError::not_found("workspace not found").unchanged())?
        };
        let actor = authority.authorize(&ws).map_err(ApiError::unchanged)?;
        let _publication = self
            .resource_publication_lock()
            .map_err(ApiError::unchanged)?;
        if let Some((mut entry, root)) = lucidos_gateway_storage::trash::Entry::find_workspace(
            &self.app_data().join("deleted"),
            &ws,
        )
        .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?
        {
            let audit = entry.audit.clone().ok_or_else(|| {
                ApiError::conflict(
                    "interrupted cleanup has no authorization; explicit Trash recovery required",
                )
                .unchanged()
            })?;
            audit
                .require_authorized(self.app_data(), id)
                .map_err(|e| ApiError::conflict(e.to_string()).unchanged())?;
            self.reconcile_cleanup_entry(
                &mut entry,
                &root,
                &cleanup_actions::FrozenResource::registered(ws),
                &mut database_exists,
            )
            .await
            .map_err(|e| ApiError::conflict(e.to_string()))?;
            return audit
                .completed(self.app_data())
                .map_err(|e| ApiError::conflict(e.to_string()));
        }
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(self.app_data(), id, actor)
            .map_err(|e| ApiError::conflict(e.to_string()))?;
        self.delete_confirmed_workspace(&ws, &audit)
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        audit
            .completed(self.app_data())
            .map_err(|e| ApiError::conflict(e.to_string()))
    }

    pub(crate) async fn delete_confirmed_workspace(
        &self,
        ws: &Workspace,
        audit: &lucidos_gateway_base::cleanup_audit::Audit,
    ) -> Result<(), BoxError> {
        self.delete_confirmed_workspace_with_peers(ws, audit, &self.storage_peer_paths()?)
            .await
    }

    async fn delete_confirmed_workspace_with_peers(
        &self,
        ws: &Workspace,
        audit: &lucidos_gateway_base::cleanup_audit::Audit,
        peers: &[PathBuf],
    ) -> Result<(), BoxError> {
        let id = ws.id.as_str();
        if self.snapshot_restore_blocks(id) {
            return Err("workspace_restoring".into());
        }
        let dir = ws.resolve_dir(self.app_data());
        self.require_unowned_by_others(ws, &dir, peers)?;
        self.require_removable(ws, &dir, postgres::Removal::New)
            .await?;
        let _owner = self.stop_for_deletion(id, &dir).await?;
        let backend = self.inner.storage.pg_backend.clone();
        let app_data = self.app_data().to_owned();
        let workspace = ws.clone();
        let folder = dir.clone();
        let (mut entry, root) = tokio::task::spawn_blocking(move || {
            lucidos_gateway_storage::trash::Entry::prepare(
                &app_data.join("deleted"),
                &workspace,
                dir,
                |path| {
                    if workspace.cleanup.backs_up_database_on_delete() {
                        postgres::cleanup_dump(&backend, &app_data, &workspace.id, &folder, path)?;
                    }
                    Ok(())
                },
            )
        })
        .await??;
        entry.audit = Some(audit.clone());
        entry.save(&root)?;
        self.advance_deletion(
            ws,
            &mut entry,
            &root,
            &finish_delete::PostgresDeletion(self),
        )
        .await
    }

    /// A requested restart is a legacy workspace's chance to move: the old
    /// engine exits first, then the new one starts at the moved path.
    async fn move_stack_once_stopped(&self, s: &mut StackRuntime, operation: &OperationGuard) {
        let moved = self
            .relocate_once_stopped(operation, s.ws.clone(), &s.resolved_dir)
            .await;
        let dir = moved.resolve_dir(self.app_data());
        if dir != s.resolved_dir {
            s.resolved_dir = dir;
            s.ws = moved;
            self.set_route(&s.ws.id, self.engine_address_of(&s.ws));
        }
    }

    /// Replace an engine after a restart request or a supervisor-observed exit.
    /// Ensure the database again and record provisioning or spawn failures.
    async fn respawn_stack(&self, s: &mut StackRuntime, window: RespawnWindow<'_>) {
        let first_boot = matches!(window, RespawnWindow::Preserve)
            && self.retryable_snapshot_first_boot(&s.ws.id).is_some();
        if !first_boot && self.snapshot_restore_blocks(&s.ws.id) {
            return;
        }
        match window {
            RespawnWindow::Fresh(_)
            | RespawnWindow::AlreadyDraining(_)
            | RespawnWindow::Refresh => {
                if !matches!(window, RespawnWindow::AlreadyDraining(_)) {
                    let sigusr1_at_ms = stop_engine_process(s).sigusr1_at_ms;
                    if let Some(span) = self.inner.restart_spans.lock().unwrap().get_mut(&s.ws.id) {
                        span.sigusr1_at_ms = sigusr1_at_ms;
                    }
                }
                s.restart_attempts = 0;
                self.start_boot_phase(&s.ws.id, BootPhase::ProvisioningDatabase);
            }
            RespawnWindow::Preserve => {
                // The supervisor already observed the exit. A live successor
                // can now be waiting for the same workspace lock.
                s.engine.take();
                self.set_boot_phase(&s.ws.id, BootPhase::ProvisioningDatabase);
            }
        }
        if let Some(operation) = window.moves_legacy_workspace() {
            self.move_stack_once_stopped(s, operation).await;
        }
        s.stop_row_subscription();
        s.last_spawn = Some(Instant::now());
        s.restart_attempts += 1;
        // The respawn acts on the accumulated misses, so clear them and let the
        // fresh engine start its boot window with a clean count.
        s.health_misses = 0;

        // Fresh attempt, so the previous attempt's reason no longer describes
        // anything. See the matching clear in `provision_and_start`.
        self.clear_boot_failure(&s.ws.id);
        let prov = match self.ensure_postgres(&s.ws).await {
            Ok(p) => p,
            Err(e) => {
                // `restart_attempts` was incremented above, so it is this
                // attempt's number.
                s.health =
                    self.respawn_failure_health(&s.ws.id, &e, s.restart_attempts, first_boot);
                s.last_error = Some(e.message);
                return;
            }
        };
        s.pg = prov.handle.clone();

        self.update_boot_phase(&s.ws.id, BootPhase::StartingEngine);
        match self.spawn_engine_for(&s.ws, &s.resolved_dir, &prov) {
            Ok(child) => {
                s.engine = Some(child);
                // This engine is the gateway's, whoever started the one it
                // replaced. A Restart or a Retry on an external engine is a
                // person asking the gateway to take the workspace over.
                s.keeper = EngineKeeper::Gateway;
                s.health = Health::Booting;
                s.last_error = None;
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] respawned '{}' (attempt {})",
                    s.ws.id,
                    s.restart_attempts
                );
            }
            Err(e) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] respawn of '{}' failed: {}",
                    s.ws.id,
                    e
                );
                // Recorded like the first attempt's, so the splash names the
                // cause and the give-up restates it.
                let e = spawn_failure(e);
                s.health =
                    self.respawn_failure_health(&s.ws.id, &e, s.restart_attempts, first_boot);
                s.last_error = Some(e.message);
            }
        }
    }

    /// One supervision pass over every stack. Liveness is not health: an engine
    /// whose PROCESS is alive but not yet answering `/api/v1/health` is still
    /// BOOTING and is left alone within [`BOOT_GRACE`]. See
    /// [`respawn_decision`] for what happens after that.
    async fn supervise_once(&self) {
        let stacks: Vec<Arc<AsyncMutex<StackRuntime>>> =
            { self.inner.stacks.lock().await.values().cloned().collect() };

        // Snapshot phase: capture each candidate stack's probe inputs under a
        // BRIEF lock, then RELEASE it. The probe must not run with the stack
        // lock held. The picker's poll takes that same per-stack lock, so
        // holding it across the up-to-5s probe stalls the picker whenever an
        // engine is slow to answer. The `StackRuntime` mutex protects in-memory
        // state, not the network round-trip.
        let mut candidates: Vec<ProbeTarget> = Vec::with_capacity(stacks.len());
        for stack in stacks {
            let (id, engine, dir, last_spawn, keeper, stream_respawn_owed) = {
                let s = stack.lock().await;
                // A stack capped as Unhealthy is left for manual retry/delete.
                if s.health == Health::Unhealthy || self.reload_owns_respawn(&s.ws.id) {
                    continue;
                }
                (
                    s.ws.id.clone(),
                    s.engine_address(),
                    s.resolved_dir.clone(),
                    s.last_spawn,
                    s.keeper,
                    s.row_subscription.stream_respawn_owed(),
                )
            };
            let awaits_rekey = keeper == EngineKeeper::Gateway && self.stamp_key(&id).is_none();
            // A concurrent delete may have removed this stack from the map, and
            // trashed its dir, while we held only the snapshot Arc. Never
            // resurrect a deleted workspace's engine and Postgres.
            if !self.inner.stacks.lock().await.contains_key(&id) {
                continue;
            }
            candidates.push(ProbeTarget {
                stack,
                id,
                engine,
                dir,
                last_spawn,
                awaits_rekey,
                may_respawn_for_stream: keeper == EngineKeeper::Gateway && stream_respawn_owed,
            });
        }

        // Probe phase: run every candidate's health probe CONCURRENTLY with no
        // stack lock held, so one slow engine never serializes the whole pass.
        // The unread count and the backup line are not read here: the stack's
        // row subscription keeps them (ADR 0756).
        let outcomes: Vec<EngineReadings> =
            futures::future::join_all(candidates.iter().map(|t| async move {
                let probe = stack::probe_engine(&t.engine, &t.dir).await;
                let lacks_stream = t.may_respawn_for_stream && !probe.event_filter;
                let idle =
                    if probe.outcome == ProbeOutcome::Healthy && (t.awaits_rekey || lacks_stream) {
                        stack::engine_is_idle(&t.engine).await
                    } else {
                        None
                    };
                (probe, idle)
            }))
            .await;

        // Apply phase: re-acquire each stack briefly to write the result back.
        for (t, (probe, idle)) in candidates.into_iter().zip(outcomes) {
            let outcome = probe.outcome;
            let mut s = t.stack.lock().await;
            // The lock was dropped across the probe, so the stack may have
            // changed under us (see `probe_result_is_stale`). `contains_key` is
            // checked WHILE holding the stack lock, matching the delete path's
            // ordering so a concurrent delete is observed as absent.
            let present = self.inner.stacks.lock().await.contains_key(&t.id);
            if self.reload_owns_respawn(&t.id)
                || self.snapshot_restore_held(&t.id)
                || probe_result_is_stale(present, t.last_spawn, s.last_spawn, s.health)
            {
                continue;
            }
            let was_healthy = s.health == Health::Healthy;
            if outcome == ProbeOutcome::Healthy {
                // An engine that answered is alive and past its boot.
                if let Some(sign) = slowness::slow_sign(outcome, true, true, probe.database) {
                    self.slowness().record_slow(&t.id, sign);
                }
                s.health = Health::Healthy;
                s.restart_attempts = 0;
                s.health_misses = 0;
                s.last_error = None;
                s.keep_row_subscription(
                    probe.event_filter,
                    &t.stack,
                    &t.engine,
                    Some(self.badge_events().clone()),
                );
                if !was_healthy {
                    self.badge_events().notify_local();
                }
                // Drop the boot phase so a later cold open starts clean, and
                // the failure message with it: this boot demonstrably worked.
                self.clear_boot_phase(&t.id);
                self.clear_boot_failure(&t.id);
                if rekey_due(t.awaits_rekey, idle) {
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] re-keying '{}': it was adopted with no stamp key, so its \
                         devices read as unattested, and it runs no turn",
                        t.id
                    );
                    self.respawn_stack(&mut s, RespawnWindow::Refresh).await;
                } else if stream_respawn_due(t.may_respawn_for_stream, probe.event_filter, idle)
                    && !self.snapshot_restore_blocks(&t.id)
                {
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] respawning '{}': its engine is older than the row stream, \
                         and it runs no turn",
                        t.id
                    );
                    s.row_subscription.note_stream_respawn();
                    self.respawn_stack(&mut s, RespawnWindow::Refresh).await;
                }
                continue;
            }

            // Not healthy, so nothing here is trustworthy: end the row
            // subscription, which clears the badge and the backup line.
            s.stop_row_subscription();
            if was_healthy {
                self.badge_events().notify_local();
            }

            let since_spawn = s.last_spawn.map(|t| t.elapsed()).unwrap_or(Duration::MAX);
            let alive = engine_process_alive(&mut s);
            if let Some(sign) =
                slowness::slow_sign(outcome, alive, since_spawn >= BOOT_GRACE, probe.database)
            {
                self.slowness().record_slow(&t.id, sign);
            }
            // Count this miss; a healthy probe resets it. Only a DEAD process
            // is ever culled, so a load spike cannot cull a working engine.
            s.health_misses = s.health_misses.saturating_add(1);

            let boot_failure = self.boot_failure(&t.id);

            match respawn_decision(
                outcome,
                alive,
                since_spawn,
                s.health_misses,
                s.restart_attempts,
                // Only a TERMINAL failure short-circuits. A retrying one is the
                // gateway narrating its own backoff; treating it as terminal
                // would latch exactly the workspace it exists to keep alive.
                boot_failure.as_ref().is_some_and(BootFailure::is_terminal),
                s.keeper,
            ) {
                // Healthy is handled above; treat defensively as a no-op.
                SuperviseAction::Healthy => {}
                SuperviseAction::Booting => s.health = Health::Booting,
                SuperviseAction::Wait => {}
                SuperviseAction::MarkUnhealthy => {
                    if self.retryable_snapshot_first_boot(&t.id).is_some() {
                        self.queue_failed_snapshot_first_boot(&t.id);
                        continue;
                    }
                    s.health = Health::Unhealthy;
                    // Gave up auto-respawning, so drop the phase: the last
                    // label would otherwise lie about a dead engine.
                    // `boot_failures` is NOT cleared here, so a reported cause
                    // outlives the phase and still reaches the splash.
                    self.clear_boot_phase(&t.id);
                    let kept = self.record_give_up(
                        &t.id,
                        failure_at_give_up(boot_failure.as_ref(), s.restart_attempts),
                    );
                    // It doubles as the picker's health-dot tooltip.
                    s.last_error = Some(kept.message());
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] '{}' marked unhealthy after {} attempts{}",
                        t.id,
                        s.restart_attempts,
                        // Which of the two ways to stop this was. Saying "not
                        // retried" of a workspace that merely ran out of
                        // attempts would send the reader hunting for a report
                        // that was never made.
                        match &boot_failure {
                            Some(f) if f.is_terminal() => " (terminal boot failure, not retried)",
                            Some(_) => " (retry budget spent)",
                            None => "",
                        }
                    );
                }
                SuperviseAction::Respawn => {
                    // Classify the owned process's exit, not the failed probe.
                    // Returned errors can be external dependency failures.
                    if !alive
                        && s.engine
                            .as_mut()
                            .and_then(|child| child.try_wait().ok().flatten())
                            .is_some_and(is_internal_engine_exit)
                    {
                        if let Err(e) = lucidos_diagnostic_log::fault::Inbox::new(&t.dir)
                            .record(lucidos_diagnostic_log::fault::FaultKind::EngineCrash)
                        {
                            lucidos_gateway_base::log_legacy!(
                                "[InternalFault] could not queue engine crash: {}",
                                e
                            );
                        }
                    }
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] respawning '{}' after {} missed probe(s) (outcome={:?}, alive={})",
                        t.id,
                        s.health_misses,
                        outcome,
                        alive
                    );
                    self.respawn_stack(&mut s, RespawnWindow::Preserve).await;
                }
                SuperviseAction::Release => {
                    // Somebody else's engine has exited, and replacing it is not
                    // the gateway's call. Drop the stack exactly as a Stop does,
                    // so the workspace reads as stopped and the next open starts
                    // an engine the gateway owns. Stack lock then map lock, the
                    // order this loop already uses above.
                    self.inner.stacks.lock().await.remove(&t.id);
                    self.clear_runtime_state(&t.id);
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] released '{}': the engine it was adopted with is gone, \
                         and the gateway does not replace one it did not start",
                        t.id
                    );
                }
            }
        }
    }
}

/// One stack's probe inputs, snapshotted under a brief lock so the health probe
/// runs WITHOUT the stack lock held. `last_spawn` is the generation marker that
/// discards a result whose engine was respawned during the unlocked window.
struct ProbeTarget {
    stack: Arc<AsyncMutex<StackRuntime>>,
    id: String,
    engine: EngineAddress,
    /// The workspace directory a healthy answer must name.
    dir: PathBuf,
    last_spawn: Option<Instant>,
    /// The gateway keeps this engine and holds no stamp key for it: one it
    /// re-adopted across a restart that was not a re-exec.
    awaits_rekey: bool,
    /// The gateway keeps this engine, has seen it lack the row stream, and has
    /// not yet respawned it for that.
    may_respawn_for_stream: bool,
}

/// What one supervise probe learned about a stack: its health, and whether it
/// is idle. Idleness is asked only of a healthy engine that a respawn waits
/// on: one awaiting its re-key, or one older than the row stream.
type EngineReadings = (stack::EngineProbe, Option<bool>);

fn rekey_due(awaits_rekey: bool, idle: Option<bool>) -> bool {
    awaits_rekey && idle == Some(true)
}

/// Whether to respawn a healthy engine that is older than the row stream, so
/// its picker row comes back (ADR 0756). Once per engine, only one the
/// gateway keeps, and only when it said it runs no turn.
fn stream_respawn_due(may_respawn: bool, event_filter: bool, idle: Option<bool>) -> bool {
    may_respawn && !event_filter && idle == Some(true)
}

fn probe_result_is_stale(
    present: bool,
    last_spawn_before: Option<Instant>,
    last_spawn_now: Option<Instant>,
    health: Health,
) -> bool {
    !present || last_spawn_before != last_spawn_now || health == Health::Unhealthy
}

/// What the supervisor should do with one stack after a single health probe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SuperviseAction {
    /// Probe succeeded. Handled before [`respawn_decision`] is called, and
    /// returned only for completeness.
    Healthy,
    /// Process alive, still inside its cold-boot window, so leave it alone.
    Booting,
    /// Not enough evidence to cull yet: within backoff, or below the miss
    /// threshold for this outcome.
    Wait,
    /// Cull and respawn the engine.
    Respawn,
    /// Hit the restart cap: mark Unhealthy and stop auto-respawning.
    MarkUnhealthy,
    /// An [`EngineKeeper::External`] engine has exited. Drop the stack rather
    /// than spawn a replacement the gateway was never asked for.
    Release,
}

fn adoptable_after_stop(
    stopped_at: Option<chrono::DateTime<chrono::Utc>>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    match stopped_at {
        None => true,
        Some(stopped) => started_at.is_some_and(|started| started > stopped),
    }
}

/// An engine that would not spawn. Retryable: the common causes (a binary
/// mid-rebuild, a transient resource limit) clear on their own, and the budget
/// bounds the rest.
fn spawn_failure(e: impl std::fmt::Display) -> ProvisionError {
    ProvisionError::transient(format!("could not spawn the engine: {e}"))
}

/// The failure a workspace carries once the supervisor gives up on it: the
/// recorded cause restated, or a cause-less one. Always terminal, because the
/// budget is spent and the boot pages must stop promising another attempt.
fn failure_at_give_up(recorded: Option<&BootFailure>, attempts: u32) -> BootFailure {
    recorded.map_or_else(BootFailure::gave_up_without_cause, |failure| {
        failure.gave_up(attempts)
    })
}

/// Pure cull-or-keep decision for one stack. `misses` is the consecutive-miss
/// count INCLUDING the current probe.
///
/// **An ALIVE engine is never culled**, whether booting, busy, `Slow`, or
/// apparently wedged. Respawning a live engine interrupts its in-flight threads
/// and, under sustained contention, feeds a cross-workspace respawn cascade. A
/// timed-out HTTP probe cannot tell "hung forever" from "busy right now". So
/// the supervisor respawns ONLY a process that has actually exited, which still
/// preserves crash recovery and lazy-start. A deadlocked-but-alive engine is
/// the rare accepted cost, and waits for a manual restart. See ADR 0014.
///
/// **And it respawns only its OWN.** An [`EngineKeeper::External`] engine that
/// exits is released rather than replaced (ADR 0101). The never-cull rule above
/// covers both kinds alike, so being external never costs a live engine
/// anything.
fn respawn_decision(
    outcome: ProbeOutcome,
    alive: bool,
    since_spawn: Duration,
    misses: u32,
    restart_attempts: u32,
    terminal_boot_failure: bool,
    keeper: EngineKeeper,
) -> SuperviseAction {
    if outcome == ProbeOutcome::Healthy {
        return SuperviseAction::Healthy;
    }
    if terminal_boot_failure {
        return SuperviseAction::MarkUnhealthy;
    }
    // Never cull an alive process. Inside the cold-boot window it is BOOTING;
    // past it, it is busy, slow or wedged, and still left alone.
    if alive {
        return if since_spawn < BOOT_GRACE {
            SuperviseAction::Booting
        } else {
            SuperviseAction::Wait
        };
    }
    // The process is not visibly alive, and this engine is not the gateway's to
    // start again: it holds none of the environment, database or model
    // configuration that one ran with. Let the stack go instead, once the
    // silence has run long enough to mean more than a busy engine.
    if keeper == EngineKeeper::External {
        return if misses >= EXTERNAL_RELEASE_MISSES {
            SuperviseAction::Release
        } else {
            SuperviseAction::Wait
        };
    }
    // The process has EXITED, so this is crash recovery: backoff, then cap.
    if since_spawn < respawn_backoff(restart_attempts) {
        return SuperviseAction::Wait;
    }
    if misses < DEAD_MISS_THRESHOLD {
        return SuperviseAction::Wait;
    }
    if restart_attempts >= RESTART_CAP {
        return SuperviseAction::MarkUnhealthy;
    }
    SuperviseAction::Respawn
}

/// Which of the two boot-window narrations the splash shows.
///
/// A RETRYING failure wins, because it carries the phase's failure AND how far
/// through the budget we are. A TERMINAL failure is not rendered here at all:
/// the caller sends it to [`proxy::failed_page`]. So a `None` phase alongside
/// one falls through to the neutral default, rather than borrowing terminal
/// text into an auto-refreshing page.
fn splash_label(failure: Option<&BootFailure>, phase: Option<BootPhase>) -> String {
    match failure.filter(|f| !f.is_terminal()) {
        Some(retrying) => retrying.message(),
        None => phase
            .map(BootPhase::label)
            .unwrap_or(boot_phase::DEFAULT_LABEL)
            .to_string(),
    }
}

/// How long to wait before the next attempt at a stack that has already failed
/// `restart_attempts` times since it was last healthy: [`RESPAWN_BACKOFF`]
/// doubling per attempt, capped at [`RESPAWN_BACKOFF_MAX`].
///
/// The first gap stays short, so a one-off engine crash recovers promptly. The
/// growth is for a REPEATING failure: without it, a workspace waiting for
/// Docker Desktop would re-run the whole provisioning sequence every five
/// seconds. Growth also buys the budget a longer wall-clock reach, which has to
/// outlast a cold Docker Desktop start rather than just five ticks.
fn respawn_backoff(restart_attempts: u32) -> Duration {
    // Shift-clamped before the multiply: 2^6 * 5s is already past the cap, so
    // anything beyond that would only risk an overflow for no behavior change.
    let grown = RESPAWN_BACKOFF
        .as_secs()
        .saturating_mul(1u64 << restart_attempts.min(6));
    Duration::from_secs(grown.min(RESPAWN_BACKOFF_MAX.as_secs()))
}

/// What the gateway does with a stack whose provisioning attempt just failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ProvisionFailureAction {
    /// Leave the stack supervised so the health monitor tries again after a
    /// backoff.
    Retry,
    /// Mark it `Unhealthy` and stop: nothing further will be attempted until the
    /// user retries from the picker.
    Latch,
}

/// Whether a failed provisioning attempt is worth another try.
///
/// Two ways to stop. A TERMINAL failure latches on the first attempt, for the
/// same reason a reported terminal boot failure does (ADR 0014): retrying
/// re-runs the identical failure, so burning the budget first only delays the
/// message. Otherwise the budget is the bound. `attempts` counts every bring-up
/// attempt since the stack was last healthy, and at [`RESTART_CAP`] the
/// workspace latches with the last cause.
fn provision_failure_action(kind: ProvisionErrorKind, attempts: u32) -> ProvisionFailureAction {
    if kind == ProvisionErrorKind::Terminal || attempts >= RESTART_CAP {
        ProvisionFailureAction::Latch
    } else {
        ProvisionFailureAction::Retry
    }
}

// Returned errors (exit 1) may be dependency/network outages. A panic or
// fatal signal is an internal crash; normal Stop/switch signals are excluded.
fn is_internal_engine_exit(status: std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    lucidos_diagnostic_log::fault::is_internal_engine_status(status.code(), status.signal())
}

/// Whether a stack's engine process is currently alive.
///
/// Both arms must stay zombie-aware. `kill(pid, 0)` succeeds for a process that
/// has already exited, and an engine wrongly read as alive is never culled by
/// [`respawn_decision`]. It would sit on the boot splash forever. The handle-less
/// arm asks the owner lock, which a zombie no longer holds.
fn engine_process_alive(s: &mut StackRuntime) -> bool {
    if let Some(child) = s.engine.as_mut() {
        return matches!(child.try_wait(), Ok(None));
    }
    stack::adopted_engine_alive(&s.resolved_dir)
}

/// Request graceful teardown and reap off-thread. The gateway may still be the
/// parent of a re-adopted engine even though re-exec dropped its Child handle.
fn stop_engine_process(s: &mut StackRuntime) -> stack::EngineDrain {
    match s.engine.take() {
        Some(child) => stack::drain_owned_engine(child),
        None => stack::drain_pidfile_engines(&s.resolved_dir),
    }
}

// ── Entry point ──────────────────────────────────────────────────────────────

/// Validate `LUCIDOS_ENGINE_BIN` points at a real, executable regular file.
/// Checking only that the var is SET is not enough: a missing, corrupt or
/// quarantined binary then surfaces as a per-workspace spawn error that
/// keeps the boot splash polling until the escape budget runs out.
fn validate_engine_bin(path: &Path) -> Result<(), BoxError> {
    // An engine binary inside a coding-agent worktree pins every spawned engine
    // to a throwaway checkout frozen at one commit (ADR 0021). Fail at boot with
    // the corrective command rather than serving stale code forever.
    // Unconditional: `LUCIDOS_ALLOW_WORKTREE_STACK` covers a session-scoped
    // direct engine only, never the machine-global gateway.
    if crate::stack::path_is_in_cc_worktree(path) {
        return Err(format!(
            "LUCIDOS_ENGINE_BIN points into a coding-agent worktree: {} — a worktree is a \
             throwaway checkout pinned to one commit, so the stack would serve a frozen \
             engine and frontend forever. Relaunch from the real checkout \
             (./scripts/web-dev.sh -w <workspace> -b). There is no opt-out here: the \
             gateway is machine-global and outlives the session that launched it.",
            path.display()
        )
        .into());
    }
    validate_engine_file(path)
}

/// A checkout with a source store starts nothing long-lived outside it.
fn refuse_bypassed_store(program: &Path) -> Result<(), BoxError> {
    match lucidos_gateway_base::build_id::bypassed_checkout(program)? {
        Some(checkout) => Err(format!(
            "{} is outside the protected build of {}, so agents can replace it. \
             Relaunch from a terminal: ./scripts/web-dev.sh -w <workspace> -b",
            program.display(),
            checkout.display()
        )
        .into()),
        None => Ok(()),
    }
}

/// The e2e harness keeps its own gateway's data inside the workspace it made
/// (`e2e_gateway_dir` in `scripts/lib/e2e_gateway.sh`). Both end with the run.
fn is_e2e_harness_data(app_data: &Path) -> bool {
    app_data.ends_with(E2E_GATEWAY_SUBPATH)
}

const E2E_GATEWAY_SUBPATH: &str = ".lucidos/e2e-gateway";

fn validate_engine_file(path: &Path) -> Result<(), BoxError> {
    let meta = std::fs::metadata(path).map_err(|e| {
        format!(
            "LUCIDOS_ENGINE_BIN does not exist: {} ({e})",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "LUCIDOS_ENGINE_BIN is not a regular file: {}",
            path.display()
        )
        .into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("LUCIDOS_ENGINE_BIN is not executable: {}", path.display()).into());
        }
    }
    Ok(())
}

/// Validate and resolve `LUCIDOS_STATIC_DIR`, the picker frontend. When set,
/// its `index.html` must exist. Otherwise the picker fails while
/// `/~/api/v1/health` still returns 200, so the packaged service supervises a
/// gateway that cannot render its own picker. Unset is fatal under a packaged
/// build, and allowed in dev.
fn resolve_static_dir(dir: Option<PathBuf>, packaged: bool) -> Result<Option<PathBuf>, BoxError> {
    match dir {
        Some(dir) => {
            let index = dir.join("index.html");
            if !index.is_file() {
                // Packaged: a missing index.html is a staging defect, so fail
                // fast. Dev: the gateway boots BEFORE the frontend build, so
                // `dist/index.html` may legitimately not exist yet on a cold
                // start. Warn rather than abort, which would wedge startup.
                if packaged {
                    return Err(format!(
                        "LUCIDOS_STATIC_DIR is set to {} but {} is missing — the picker frontend \
                         is not staged",
                        dir.display(),
                        index.display()
                    )
                    .into());
                }
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] LUCIDOS_STATIC_DIR {} has no index.html yet — picker unavailable \
                     until the frontend build completes",
                    dir.display()
                );
            }
            Ok(Some(dir))
        }
        None if packaged => Err(
            "LUCIDOS_STATIC_DIR must be set in a packaged build (the picker frontend resource)"
                .into(),
        ),
        None => Ok(None),
    }
}

/// `lucidos-gateway` entry point.
/// How [`run`] ended, short of an error.
#[derive(Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// Served, then stopped on request.
    Stopped,
    /// Another gateway owns this data directory, so this one touched nothing.
    AlreadyRunning,
}

/// The exit code of a gateway that found its data directory already owned.
/// `scripts/lib/gateway_supervisor.sh` stops on it rather than respawning.
pub const ALREADY_RUNNING_EXIT: u8 = 75;

/// `inherited_lock_fd` comes from [`take_inherited_lock_fd`], and
/// `inherited_stamp_keys` from [`crate::stamp_handover::take_inherited`].
pub async fn run(
    inherited_lock_fd: Option<String>,
    inherited_stamp_keys: crate::stamp_handover::StampKeys,
    disposable: Option<lucidos_home::disposable::Scope>,
) -> Result<RunOutcome, BoxError> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install rustls CryptoProvider");
    let mut reload_metadata: GatewayReloadMetadata = std::env::var(RELOAD_METADATA_ENV)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let desktop_data = std::env::var_os(lucidos_diagnostic_log::DESKTOP_GATEWAY_DATA_ENV);
    raise_fd_limit();

    lucidos_home::ensure()?;
    let app_data = lucidos_home::gateway_data_dir().ok_or("HOME not set")?;
    // Held as a `run()` local for this gateway's whole life. First, so a loser
    // never loads the registry, probes an engine or reclaims one (ADR 0438).
    let Some(_owner_lock) = claim_data_dir(&app_data, inherited_lock_fd.as_deref())? else {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] another gateway already owns {}, so this one exits",
            app_data.display()
        );
        return Ok(RunOutcome::AlreadyRunning);
    };
    lucidos_gateway_base::diagnostic_log::start(&app_data)?;
    let registry_path = registry::registry_path(&app_data);
    // The dev default, and only the no-env fallback: both real launch paths
    // pass `LUCIDOS_API_PORT`. Dev injects 5251 and the packaged app 5252, so
    // the two coexist out of the box. Named from `lucidos-installs`, which the
    // scan also reads, rather than repeated here under the packaged name.
    let gateway_port = std::env::var("LUCIDOS_API_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(lucidos_installs::DEFAULT_DEV_GATEWAY_PORT);
    // Resolved before the resource validation, because it drives both the
    // picker's dev-only self-reload control and the static-dir check below.
    let packaged = matches!(
        std::env::var("LUCIDOS_PACKAGED").unwrap_or_default().trim(),
        "1" | "true" | "yes" | "on"
    );
    let has_desktop_client = cfg!(target_os = "macos")
        && packaged
        && disposable.is_none()
        && lucidos_gateway_base::diagnostic_log::owns_client_data(
            &app_data,
            desktop_data.as_deref().map(Path::new),
        );

    // Validate the resources the gateway REQUIRES at boot: present and
    // executable, not merely named by a set env var. Fail fast with a
    // path-bearing reason.
    let engine_bin = std::env::var_os("LUCIDOS_ENGINE_BIN")
        .map(PathBuf::from)
        .ok_or("LUCIDOS_ENGINE_BIN must point at the lucidos-engine binary")?;
    if disposable.is_some() {
        validate_engine_file(&engine_bin)?;
    } else {
        validate_engine_bin(&engine_bin)?;
        if !is_e2e_harness_data(&app_data) {
            refuse_bypassed_store(&engine_bin)?;
        }
    }
    let static_dir = resolve_static_dir(
        std::env::var_os("LUCIDOS_STATIC_DIR").map(PathBuf::from),
        packaged,
    )?;
    // The gateway fronts every workspace API and its own destructive control
    // plane, so `net_config` resolves its bind loopback-first. With nothing set
    // the default is loopback-only, and a malformed value fails safe to
    // loopback, never to all interfaces.
    let network = net_config::read_network_toml();
    let gateway_bind_addr_env = std::env::var("LUCIDOS_GATEWAY_BIND_ADDR").ok();
    let gateway_bind_all_env = std::env::var("LUCIDOS_GATEWAY_BIND_ALL").ok();
    let gateway_bind_choice = net_config::resolve_gateway_bind(
        gateway_bind_addr_env.as_deref(),
        gateway_bind_all_env.as_deref(),
        network.gateway_bind.as_deref(),
    );
    let pg_backend = PgBackend::from_env()?;
    lucidos_gateway_base::log!("[Gateway] Lucidos workspace gateway starting...");
    lucidos_gateway_base::log_legacy!("[Gateway] app-data: {}", app_data.display());
    lucidos_gateway_base::log_legacy!("[Gateway] registry: {}", registry_path.display());
    lucidos_gateway_base::log_legacy!("[Gateway] engine binary: {}", engine_bin.display());
    lucidos_gateway_base::log_legacy!(
        "[Gateway] static dir: {}",
        static_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(none — picker unavailable)".to_string())
    );
    lucidos_gateway_base::log_legacy!(
        "[Gateway] gateway bind: {}",
        net_config::bind_scope_label(&gateway_bind_choice)
    );
    lucidos_gateway_base::log_legacy!("[Gateway] postgres backend: {:?}", pg_backend);

    let mut registry = Registry::load(&registry_path)?;
    // Packaged only. Dev seeds `autostart: false` deliberately, so migrating
    // there would spawn every workspace the launcher has ever registered. A
    // failed save is logged rather than fatal, and retries next boot.
    if packaged {
        if let Some(changed) = registry.migrate_to_current() {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] registry migrated to v{REGISTRY_VERSION}: {changed} workspace(s) now \
                 start with the background service (change it per workspace in the picker)"
            );
            if let Err(e) = registry.save(&registry_path) {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] could not save the migrated registry: {e}"
                );
            }
        }
    }
    // Mint before serving, and treat a failure as fatal. A gateway with no
    // local token can authenticate no local caller. The CLI, the dev scripts
    // and both e2e suites would then fail one request at a time. Failing here
    // says why, once.
    let local_token = auth::ensure_local_token()?;
    // Its delivery-scoped sibling, on the same terms. The hook socket presents
    // this on its engine hop, so a gateway without it could forward no delivery
    // to an engine that requires a credential.
    let hook_socket_token = auth::ensure_hook_socket_token()?;
    // Per gateway, under this process's own data dir, so the packaged app and a
    // dev checkout never share one file. The old device store migrates into
    // the log once, and the device cut below then revokes what it carried.
    let legacy_devices = auth::legacy_paired_devices_path();
    let (event_log, mut directory, opened) =
        lucidos_gateway_base::gateway_event_log::open(&app_data, legacy_devices.as_deref())?;
    match opened {
        lucidos_gateway_base::gateway_event_log::Opened::Migrated(count) => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] moved {} paired device(s) into the gateway event log at {}",
                count,
                event_log.path().display()
            )
        }
        lucidos_gateway_base::gateway_event_log::Opened::RepairedTornTail => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] cut a torn last line off the gateway event log at {}",
                event_log.path().display()
            )
        }
        lucidos_gateway_base::gateway_event_log::Opened::Replayed
        | lucidos_gateway_base::gateway_event_log::Opened::Fresh => {}
    }
    // Before serving, so no pre-https device credential is honoured even once.
    if let Some(count) = lucidos_gateway_base::gateway_event_log::cut_devices_once(
        &event_log,
        &mut directory,
        &app_data,
        legacy_devices.as_deref(),
    )? {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] loopback moved to https: revoked {count} paired device(s), \
             each pairs again once"
        );
    }
    let paired_gateways = crate::gateway_protocol::PairedGatewayStore::load(
        crate::gateway_protocol::paired_gateways_path(&app_data),
    )?;
    let remote_gateways = crate::remote_gateways::RemoteGatewayStore::load(
        lucidos_gateway_base::auth::remote_gateways_path(&app_data),
    )?;
    let workspace_order = crate::workspace_order::WorkspaceOrderStore::load(
        crate::workspace_order::workspace_order_path(&app_data),
    );
    lucidos_gateway_base::log_legacy!(
        "[Gateway] inbound auth ready: {} paired device(s), local token at {}",
        directory.devices.devices.len(),
        auth::local_token_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<unknown>".into())
    );
    // The release check needs both, and `app_data` moves into the struct below.
    let exe_path = std::env::current_exe().ok();
    let release_app_data = app_data.clone();
    let workspaces_root = match &disposable {
        Some(scope) => scope.workspaces(),
        None => lucidos_home::workspaces_dir().ok_or("Lucidos home unavailable")?,
    };
    if let (None, Some(exe)) = (&disposable, exe_path.as_deref()) {
        match lucidos_installs::records::record_running(exe, &app_data) {
            Ok(Some(record)) => lucidos_gateway_base::log_legacy!(
                "[Installs] recorded the install under {}, so new agents cannot write its runtime",
                record.prefix.display()
            ),
            Ok(None) => {}
            Err(e) => lucidos_gateway_base::log_legacy!(
                "[Installs] WARNING: could not record this install, so agents of other \
                 Lucidos installs can still write its runtime: {e}"
            ),
        }
    }
    let install_roots = if disposable.is_none() {
        lucidos_installs::ScanRoots::for_machine()
    } else {
        None
    };
    // Before the peer client and the engines: both read the CA's public copy.
    let loopback = tokio::task::spawn_blocking(loopback_tls).await??;

    let badge_events = crate::badge_events::BadgeEvents::new();
    remote_gateways.attach_badge_events(badge_events.clone());
    let approval_keys = Arc::new(crate::approval_keys::ApprovalKeyRegistry::with_storage(
        app_data.join("owner_approval_webauthn.json"),
        directory.approval_epochs.clone(),
    ));
    let state =
        GatewayState {
            inner: Arc::new(GatewayInner {
                storage: lucidos_gateway_storage::storage_state::StorageState::new(
                    pg_backend,
                    registry_path,
                    workspaces_root,
                    lucidos_home::path().ok_or("Lucidos home unavailable")?,
                    lucidos_home::private::relocated(),
                ),
                #[cfg(test)]
                engine_address_factory: EngineAddress::for_workspace,
                device_cookie_name: auth::device_cookie_name(&app_data),
                gateway_id: lucidos_gateway_base::gateway_identity::load_or_create(&app_data)?,
                restore_uploads: crate::restore_upload::RestoreUploads::new(
                    crate::restore_upload::restore_uploads_path(&app_data),
                ),
                restore: RwLock::new(PickerRestore::load(&app_data)?),
                app_data,
                has_desktop_client,
                gateway_port,
                bind_choice: gateway_bind_choice,
                local_token,
                hook_socket_token,
                directory: Mutex::new(directory),
                pending_returns: Mutex::default(),
                event_log: Mutex::new(event_log),
                pending_pairings: Mutex::new(pairing::PendingPairings::new(
                    pairing::PairingKind::Device,
                )),
                paired_gateways,
                remote_gateways,
                badge_events,
                workspace_order,
                peer_connection: crate::peer_connection::PeerConnection::new()?,
                relay_traffic: Arc::default(),
                live_connections: Arc::default(),
                approval_keys,
                relay_probes: Default::default(),
                remote_navigations: Default::default(),
                refusal_log: Mutex::new(auth::LogThrottle::default()),
                certs: Arc::default(),
                engine_bin,
                static_dir,
                packaged,
                registry: Mutex::new(registry),
                disposable,
                stacks: AsyncMutex::new(HashMap::new()),
                device_unread_reads: Mutex::default(),
                starting: AsyncMutex::new(HashSet::new()),
                stopped_at: RwLock::new(HashMap::new()),
                routes: RwLock::new(HashMap::new()),
                engine_contracts: RwLock::default(),
                stamp_keys: RwLock::new(inherited_stamp_keys),
                boot_phases: RwLock::new(HashMap::new()),
                boot_failures: RwLock::new(HashMap::new()),
                snapshot_restores: Mutex::new(HashSet::new()),
                control_jobs: Default::default(),
                #[cfg(test)]
                snapshot_test: Mutex::new(None),
                operation_locks: Default::default(),
                install_roots,
                pending_binds: RwLock::new(BTreeSet::new()),
                public_port: std::sync::OnceLock::new(),
                exe_path: exe_path.clone(),
                binary_check: Mutex::new(GatewayBinaryCheck::after_exec(
                    reload_metadata.binary.take(),
                    exe_path.as_deref(),
                )),
                scheduled_reload: Mutex::new(None),
                restart_spans: Mutex::new(
                    std::env::var(RELOAD_RESTART_SPANS_ENV)
                        .ok()
                        .and_then(|json| serde_json::from_str(&json).ok())
                        .unwrap_or_default(),
                ),
                handed_over: Mutex::new(BTreeSet::new()),
                release_check: release_check::ReleaseCheck::new(
                    &release_check::Deployment::from_env(packaged, exe_path, release_app_data),
                ),
                slowness: slowness::Slowness::default(),
                update_relay: lucidos_gateway_releases::update_relay::UpdateRelay::default(),
            }),
        };
    lucidos_gateway_base::log_legacy!("[Gateway] build id: {}", GATEWAY_BUILD_ID);
    state
        .release_check()
        .set_local_origin(lucidos_local_token::client::origin(gateway_port));
    state.release_check().log_update_address();
    // What else is installed, and whether anything contends for a port. One
    // pass at boot, so a support log carries the answer without anybody asking
    // for it. The loud arm fires only on contention, never on coexistence.
    if state.inner.disposable.is_none() {
        lucidos_gateway_base::installs::log_boot_summary(&state.install_inventory());
    }

    let handed_over = handover_after_reload(std::env::args().skip(1));
    state
        .inner
        .handed_over
        .lock()
        .unwrap()
        .extend(handed_over.iter().map(|(id, _)| id.clone()));
    let snapshot_recovery = if state.inner.disposable.is_none() {
        state
            .boot_registered_workspaces(&handed_over, reload_metadata.drains)
            .await
    } else {
        HashSet::new()
    };

    for (id, kind) in handed_over {
        if snapshot_recovery.contains(&id) {
            continue;
        }
        let restarter = state.clone();
        match kind {
            Handover::Restart => {
                tokio::spawn(async move { restarter.restart_handed_over(&id).await });
            }
            Handover::Start => {
                tokio::spawn(async move { restarter.start_handed_over(&id).await });
            }
            Handover::Respawn => {}
        }
    }

    // Durable remote credential rotation: recover on startup, then retry hourly.
    if state.inner.disposable.is_none() {
        let rotator = state.clone();
        tokio::spawn(async move {
            loop {
                rotator
                    .remote_gateways()
                    .rotate_due(rotator.peer_connection())
                    .await;
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
    }

    // Relayed revocation: replay what peers have not acknowledged, then follow.
    if state.inner.disposable.is_none() {
        tokio::spawn(crate::remote_gateways::propagate_revocations(state.clone()));
    }

    // Refresh callbacks for trusted peers, including after an offline peer returns.
    if state.inner.disposable.is_none() {
        let registrar = state.clone();
        tokio::spawn(async move {
            loop {
                let external = crate::net_config::external_address(registrar.gateway_port());
                crate::badge_return::register_with_peers(&registrar, external.origin.as_deref())
                    .await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    // Staged restore uploads expire 24 h after their last chunk (ADR 0810).
    // The first pass also drops an archive a restore held when we stopped.
    {
        let sweeper = state.clone();
        tokio::spawn(async move {
            use crate::restore_upload::{now_secs, SWEEP_INTERVAL};
            sweeper.restore_uploads().sweep_on_start(now_secs());
            loop {
                tokio::time::sleep(SWEEP_INTERVAL).await;
                sweeper.restore_uploads().sweep(now_secs());
            }
        });
    }

    // Supervisor.
    {
        let sup = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SUPERVISE_INTERVAL).await;
                // Adopt before supervising. A workspace picked up on this tick
                // then gets its first health read and unread count in the same
                // pass.
                sup.adopt_running_engines().await;
                sup.supervise_once().await;
            }
        });
    }

    // Release-check backstop (ADR 0108). A window asking for a refresh is the
    // usual trigger. Both paths share one staleness gate, so this fires only
    // for a gateway nobody is looking at. The first tick waits out a
    // pid-derived offset, which spreads the fleet without a randomness source.
    if state.inner.disposable.is_none() {
        let checker = state.clone();
        let offset = Duration::from_secs(u64::from(std::process::id() % 300));
        tokio::spawn(async move {
            tokio::time::sleep(offset).await;
            loop {
                checker.release_check().refresh(false).await;
                tokio::time::sleep(release_check::POLL_INTERVAL).await;
            }
        });
    }

    // Slowness sampler (ADRs 0274, 0283). Each sample makes syscalls and, during an
    // episode, reads every process, so it runs on a blocking thread.
    {
        let watcher = state.clone();
        tokio::spawn(async move {
            loop {
                let sampler = watcher.clone();
                let engines = sampler.running_engines().await;
                let volumes = sampler.slowness_volumes().await;
                let _ = tokio::task::spawn_blocking(move || {
                    sampler
                        .slowness()
                        .sample(|| sampler.lucidos_roots(engines), &volumes)
                })
                .await;
                tokio::time::sleep(slowness::SAMPLE_INTERVAL).await;
            }
        });
    }

    if state.inner.disposable.is_none() {
        start_managed_tls(&state, gateway_port, &gateway_bind_choice);
    }
    serve(state, gateway_port, gateway_bind_choice, loopback).await?;
    Ok(RunOutcome::Stopped)
}

/// Load the loopback CA, creating it on first boot, and mint the leaf every
/// loopback connection gets (ADR 0745). `run` calls it before it builds a
/// loopback client or spawns an engine, so the public copy exists first.
///
/// Fatal when it fails: loopback serves nothing but TLS, so a gateway without
/// the CA could serve no local client. The error names its cure.
fn loopback_tls() -> Result<tls::LoopbackTls, BoxError> {
    let dir = lucidos_loopback_ca::CaDir::resolve()
        .ok_or("no home directory, so no loopback CA. Set HOME and start again.")?;
    let ca = lucidos_loopback_ca::LoopbackCa::ensure(&dir)?;
    let resolver = lucidos_loopback_ca::LeafResolver::new(ca, |e| {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] could not renew the loopback certificate: {e}"
        );
    })?;
    Ok(resolver.into_server_config()?)
}

/// Settle the TLS source (`lucidos_gateway_tls::managed`) and keep a tailnet one fresh.
/// A loopback-only gateway serves the tailnet name nothing, so it asks for none.
fn start_managed_tls(state: &GatewayState, port: u16, bind_choice: &net_config::BindChoice) {
    let certs = state.certs();
    if net_config::serves_tls_from_env() {
        let cert = std::env::var("LUCIDOS_TLS_CERT").unwrap_or_default();
        let operator = tls::OperatorCert::public(&std::fs::read(cert.trim()).unwrap_or_default());
        certs.record(tls::TlsState::operator(&operator));
        certs.set_operator(operator);
    }
    let plan = net_config::bind_plan(bind_choice, port);
    let reaches_network = |addr: &SocketAddr| !tls::is_loopback(*addr);
    if !plan
        .required
        .iter()
        .chain(&plan.optional)
        .any(reaches_network)
    {
        certs.record(certs.without_tailnet(
            "The gateway listens on this machine only, so no tailnet name reaches it.".into(),
        ));
        return;
    }
    // An optional address joins once `serve_optional_address` binds it.
    certs.set_listeners(
        plan.required
            .iter()
            .filter(|addr| reaches_network(addr))
            .map(|addr| addr.ip())
            .collect(),
    );
    let dir = tls::managed::tls_dir(state.app_data());
    tls::managed::spawn_refresh(
        certs.clone(),
        Arc::new(tls::managed::Tailscaled),
        dir,
        lucidos_gateway_base::diagnostic_log::legacy,
    );
}

/// The gateway's whole HTTP surface, assembled.
///
/// Split out of [`serve`] so a test drives the SAME router the process serves,
/// rather than a restatement of the route table. A test that rebuilds the table
/// proves only that its own copy agrees with itself. That is how `control.rs`
/// kept a module note claiming the control plane rested on the loopback bind,
/// years after [`crate::auth_api::enforce`] became its real door: the unit tests
/// underneath exercised `control_request_allowed` alone, so nothing failed when
/// the comment stopped being true.
pub(crate) fn gateway_router(state: GatewayState) -> Router {
    let router = Router::new()
        .route(crate::peers::GATEWAY_HEALTH_PATH, get(gateway_health))
        .route(
            crate::oauth_callback::HANDOFF_PATH,
            get(crate::oauth_callback::handoff),
        )
        .route(
            lucidos_gateway_constants::OAUTH_WEB_CALLBACK_PATH,
            get(crate::oauth_callback::web_callback),
        )
        .nest("/~/updates/local", crate::local_updates::router())
        .nest("/~/api/v1/control", crate::control::router())
        .nest("/~/api/v1/auth", crate::auth_api::router())
        .nest(
            crate::client_log::CLIENT_LOG_ROOT,
            crate::client_log::router(),
        )
        .merge(crate::diagnostic_report::router())
        .nest(
            "/~/api/v1/remote-gateways",
            crate::remote_gateways::router(),
        )
        .nest(
            "/~/api/v1/remote-workspaces",
            crate::remote_workspaces::router(),
        )
        .nest(
            "/~/api/v1/workspace-calls",
            crate::workspace_calls::router(),
        )
        .nest(
            "/~/api/v1/workspace-operations",
            crate::workspace_operations::router(),
        )
        .nest(
            crate::gateway_protocol::GATEWAY_API_ROOT,
            crate::gateway_protocol::router(state.clone()),
        )
        .fallback(fallback)
        // Authorization sits in front of EVERYTHING: the proxy into each
        // workspace, the control plane and the picker's own API. Layered after
        // every route is registered, because `Router::layer` covers only what
        // came before it, and a route this misses is a route with no auth.
        // `auth_api::is_public_path` is the entire exemption list.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth_api::enforce,
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            disposable_boundary,
        ))
        .with_state(state);
    let router = if permissive_cors_enabled() {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] permissive CORS enabled by LUCIDOS_PERMISSIVE_CORS"
        );
        router.layer(CorsLayer::permissive())
    } else {
        router
    };
    // Outermost: plain HTTP on an address that serves HTTPS never reaches a
    // route, so no credential travels over it. Only a proxied hop on loopback
    // passes.
    router.layer(axum::middleware::from_fn(
        lucidos_gateway_tls::plaintext_gate,
    ))
}

async fn disposable_boundary(
    State(state): State<GatewayState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if state.inner.disposable.is_some()
        && !lucidos_gateway_base::disposable::request_allowed(
            request.method().as_str(),
            request.uri().path(),
        )
    {
        return (StatusCode::FORBIDDEN, "unavailable in disposable mode").into_response();
    }
    next.run(request).await
}

/// Build the gateway router and serve it, with TLS when certs are configured.
/// `/~/api/v1/health` and `/~/api/v1/control/*` are the gateway's own, and
/// every other path falls through to [`fallback`].
async fn serve(
    state: GatewayState,
    port: u16,
    bind_choice: net_config::BindChoice,
    loopback: tls::LoopbackTls,
) -> Result<(), BoxError> {
    let router = gateway_router(state.clone());

    // Every address to listen on, split by what a bind failure MEANS. A
    // specific `Address` ALSO binds loopback, so the dev launch scripts and
    // each engine's Apply-restart callback keep reaching the gateway over
    // `127.0.0.1`. `bind_plan` makes loopback the REQUIRED half and the
    // configured address the retryable one, since at boot it may not exist yet.
    let mut plan = net_config::bind_plan(&bind_choice, port);
    let handle = axum_server::Handle::new();
    install_shutdown(handle.clone());

    // Loopback always serves the loopback CA's leaf. An operator certificate
    // serves TLS on every other address, beside the managed one on a tailnet
    // address; otherwise the managed one serves non-loopback connections.
    // Decided through `serves_tls`, which
    // treats a set-but-empty value as unset: that is how a launch script spells
    // "unset", and `from_pem_file("", "")` would stop the gateway serving.
    // Trimmed because `serves_tls` trims and `from_pem_file` does not.
    let tls = if net_config::serves_tls_from_env() {
        let cert = std::env::var("LUCIDOS_TLS_CERT").unwrap_or_default();
        let key = std::env::var("LUCIDOS_TLS_KEY").unwrap_or_default();
        tls::ListenerTls::Operator(
            axum_server::tls_rustls::RustlsConfig::from_pem_file(cert.trim(), key.trim()).await?,
            state.certs().clone(),
            loopback,
        )
    } else {
        tls::ListenerTls::Managed(state.certs().clone(), loopback)
    };

    // The required addresses, bound BEFORE anything is served so a failure is
    // fatal and reported as one.
    let mut serving = Vec::with_capacity(plan.required.len() + 2);
    for listener in bind_required_and_log(&plan.required, port, &tls)? {
        let held = listener.local_addr()?;
        plan.optional.retain(|addr| *addr != held);
        serving.push(serve_listener(
            listener,
            router.clone(),
            handle.clone(),
            tls.clone(),
        ));
    }

    // The hook socket, on its own port and its own router (`crate::hook_socket`).
    // Plain http, loopback unless `LUCIDOS_HOOK_BIND_ADDR` widens it: this is
    // what `tailscale funnel` maps, and funnel proxies from this machine. It shares the shutdown handle, so SIGUSR1
    // stops both listeners together.
    //
    // Nothing about it is fatal, at bind time or later. The gateway's job is
    // serving workspaces, so refusing to start (or dying mid-flight) over a
    // webhook surface nobody may be using is the wrong trade. Its failures are
    // logged and it stops answering, while every workspace keeps serving.
    if let Some(hook) = hook_socket::resolved_hook_port(port) {
        let addr = hook_socket::resolved_bind_addr(hook);
        match std::net::TcpListener::bind(addr) {
            Ok(listener) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] hook socket listening on http://{addr}"
                );
                let hook_serving = serve_listener(
                    listener,
                    hook_socket::router(state.clone()),
                    handle.clone(),
                    tls::ListenerTls::Plain,
                );
                serving.push(Box::pin(async move {
                    if let Err(e) = hook_serving.await {
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] the hook socket stopped serving ({e}); \
                             workspaces are unaffected"
                        );
                    }
                    Ok(())
                }));
            }
            Err(e) => lucidos_gateway_base::log_legacy!(
                "[Gateway] could not bind the hook socket on {addr} ({e}); \
                 webhook deliveries will not be accepted"
            ),
        }
    }

    // The loopback OAuth callback port (`crate::oauth_callback`). Never fatal:
    // another install may hold it, and each address retries until it is free.
    // Spawned, not joined, because a retrying bind never ends on shutdown.
    // This machine-wide port must stay with persistent installations.
    if state.inner.disposable.is_none() {
        for addr in crate::oauth_callback::bind_addrs() {
            tokio::spawn(crate::oauth_callback::serve(
                addr,
                state.clone(),
                handle.clone(),
            ));
        }
    }

    // The public listener: loopback unless `LUCIDOS_PUBLIC_BIND_ADDR` widens
    // it, plain, the whole router, and every request stamped public
    // (`crate::pairing`). A tunnel or reverse proxy points here. Not fatal,
    // for the hook socket's reason above.
    if let Some(public) = pairing::resolved_public_port(port) {
        let addr = pairing::resolved_public_bind_addr(public);
        match std::net::TcpListener::bind(addr) {
            Ok(listener) => {
                lucidos_gateway_base::log_legacy!("[Gateway] public listener on http://{addr}");
                let _ = state.inner.public_port.set(public);
                let public_serving = Box::pin(
                    axum_server::from_tcp(listener)
                        .acceptor(tls::GatewayAcceptor::public(tls::ListenerTls::Plain))
                        .handle(handle.clone())
                        .serve(router.clone().into_make_service()),
                );
                serving.push(Box::pin(async move {
                    if let Err(e) = public_serving.await {
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] the public listener stopped serving ({e})"
                        );
                    }
                    Ok(())
                }));
            }
            Err(e) => lucidos_gateway_base::log_legacy!(
                "[Gateway] could not bind the public listener on {addr} ({e}); \
                 a tunnel on the main port is still judged by its forwarding headers"
            ),
        }
    }

    // The optional ones, each retried in its own task until the address exists.
    // Recorded as pending first so `/~/api/v1/health` is honest from the very
    // first request, rather than only after the first failed attempt.
    if !plan.optional.is_empty() {
        if let Ok(mut pending) = state.inner.pending_binds.write() {
            pending.extend(plan.optional.iter().copied());
        }
        for addr in plan.optional {
            tokio::spawn(serve_optional_address(
                addr,
                router.clone(),
                handle.clone(),
                tls.clone(),
                state.clone(),
            ));
        }
    }

    // Serve the required addresses concurrently under the one shared shutdown
    // `Handle`. Every one is already bound, so this ends only on shutdown or on
    // a listener failing mid-flight.
    futures::future::try_join_all(serving).await?;
    Ok(())
}

/// Bind the required addresses plus the `[::1]` half of loopback
/// (`lucidos_loopback_listener`), then announce each, as [`bind_and_log`] does.
fn bind_required_and_log(
    required: &[SocketAddr],
    port: u16,
    tls: &tls::ListenerTls,
) -> std::io::Result<Vec<std::net::TcpListener>> {
    let bound = lucidos_loopback_listener::bind(required)?;
    if let Some(e) = &bound.ipv6_loopback_unavailable {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] {}",
            lucidos_loopback_listener::describe_unavailable(bound.port().unwrap_or(port), e)
        );
    }
    for listener in &bound.listeners {
        let addr = listener.local_addr()?;
        lucidos_gateway_base::log_legacy!(
            "[Gateway] listening on {addr} ({})",
            tls.scheme_label(addr)
        );
    }
    Ok(bound.listeners)
}

/// Bind one address and announce it, in that order. Announcing first would
/// leave a gateway that died on `EADDRNOTAVAIL` claiming to listen on the
/// address it had just failed to acquire.
fn bind_and_log(
    addr: SocketAddr,
    tls: &tls::ListenerTls,
) -> std::io::Result<std::net::TcpListener> {
    let listener = std::net::TcpListener::bind(addr)?;
    lucidos_gateway_base::log_legacy!("[Gateway] listening on {addr} ({})", tls.scheme_label(addr));
    Ok(listener)
}

/// Serve an already-bound listener, deciding each connection's scheme through
/// `tls`. Boxed because the caller keeps every listener in one collection.
pub(crate) fn serve_listener(
    listener: std::net::TcpListener,
    router: Router,
    handle: axum_server::Handle,
    tls: tls::ListenerTls,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>> {
    Box::pin(
        axum_server::from_tcp(listener)
            .acceptor(tls::GatewayAcceptor::new(tls))
            .handle(handle)
            .serve(router.into_make_service()),
    )
}

/// First re-attempt delay for an optional bind, and the ceiling the backoff
/// doubles up to. A tailnet interface takes seconds to appear after login, so
/// the first retries are quick; the ceiling keeps a machine that never joins
/// from spinning.
const OPTIONAL_BIND_RETRY_START: Duration = Duration::from_secs(1);
const OPTIONAL_BIND_RETRY_MAX: Duration = Duration::from_secs(30);

/// Backoff schedule for an optional bind: double, capped. Pure so the schedule
/// is pinned by a test rather than by reading the loop.
fn next_bind_retry_delay(current: Duration) -> Duration {
    std::cmp::min(current * 2, OPTIONAL_BIND_RETRY_MAX)
}

/// Hold one optional address for the life of the process: bind it when it
/// exists, serve it, and go back to waiting if it goes away.
///
/// This is what makes a configured tailnet or LAN address non-fatal. At boot,
/// launchd starts the service before `tailscaled` has assigned the machine's
/// `100.x` address, so binding it fails with `EADDRNOTAVAIL`. Retrying here
/// means the listener appears a few seconds later, with nothing for the user to
/// do, while loopback has been serving the whole time.
///
/// Logging is one line per state change rather than one per attempt. The first
/// failure states the reason AND the retry cadence, so the silence that follows
/// reads as "still retrying" rather than as a process that gave up.
async fn serve_optional_address(
    addr: SocketAddr,
    router: Router,
    handle: axum_server::Handle,
    tls: tls::ListenerTls,
    state: GatewayState,
) {
    let mut delay = OPTIONAL_BIND_RETRY_START;
    let mut reported: Option<std::io::ErrorKind> = None;
    loop {
        match bind_and_log(addr, &tls) {
            Ok(listener) => {
                if let Ok(mut pending) = state.inner.pending_binds.write() {
                    pending.remove(&addr);
                }
                state.certs().add_listener(addr.ip());
                reported = None;
                // `Ok` is the shutdown handle firing, so the whole process is
                // going down. An `Err` is the listener failing because the
                // interface went away, so fall through to re-binding.
                match serve_listener(listener, router.clone(), handle.clone(), tls.clone()).await {
                    Ok(()) => return,
                    Err(e) => {
                        lucidos_gateway_base::log_legacy!(
                            "[Gateway] stopped listening on {addr} ({e}); re-binding"
                        );
                        if let Ok(mut pending) = state.inner.pending_binds.write() {
                            pending.insert(addr);
                        }
                        state.certs().remove_listener(addr.ip());
                    }
                }
                // Backoff is NOT reset by a successful bind, only by a serve
                // that ran to shutdown, which returns above. An address that
                // binds and then fails to serve would otherwise re-bind and
                // re-fail with no delay, spinning a core. Keeping the schedule
                // makes a flapping interface back off like an absent one.
                tokio::time::sleep(delay).await;
                delay = next_bind_retry_delay(delay);
            }
            Err(e) => {
                if reported != Some(e.kind()) {
                    reported = Some(e.kind());
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] cannot bind {addr} yet ({e}); serving loopback meanwhile and \
                         retrying every {}s at most until it appears",
                        OPTIONAL_BIND_RETRY_MAX.as_secs()
                    );
                }
                tokio::time::sleep(delay).await;
                delay = next_bind_retry_delay(delay);
            }
        }
    }
}

fn permissive_cors_enabled() -> bool {
    permissive_cors_enabled_value(std::env::var("LUCIDOS_PERMISSIVE_CORS").ok().as_deref())
}

fn permissive_cors_enabled_value(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true" | "yes" | "on"))
}

/// Gateway-own health (`/~/api/v1/health`). The launcher polls this.
///
/// `status` stays `ok` while an address is pending: the gateway IS serving, and
/// the launcher's poll must not be held back by a tailnet that has not come up.
/// The degraded reachability is reported alongside, in `pending_binds`, so it
/// is inspectable without reading the log.
///
/// The route is public, and a wide bind answers anyone on the network. So the
/// release, the workspace count and `pending_binds` go only to a credentialed
/// caller. A stranger gets what a peer probe needs to identify this gateway.
async fn gateway_health(
    State(state): State<GatewayState>,
    connection: lucidos_gateway_tls::Connection,
    headers: axum::http::HeaderMap,
) -> axum::Json<serde_json::Value> {
    // Only what any TLS handshake shows: no expiry, no error.
    let tls = state.certs().state();
    let mut body = serde_json::json!({
        "status": "ok",
        "role": crate::peers::GATEWAY_ROLE,
        "instance_id": instance_id(),
        (crate::return_access::PROOF_CAPABILITY): true,
        "frontend_preview_key": lucidos_gateway_stamp::frontend_preview::key(state.gateway_id()),
        "gateway_protocol": crate::gateway_protocol::GATEWAY_PROTOCOL,
        "workspace_client": crate::remote_browser::contract(),
        "tls": {
            "source": tls.source,
            "https_origin": tls.https_origin(state.gateway_port()),
        },
    });
    let form = auth::CookieForm::of(&headers, &connection);
    if state.authorize(&headers, form) != auth::Authorization::Unauthorized {
        let count = state.inner.routes.read().map(|r| r.len()).unwrap_or(0);
        let pending: Vec<String> = state
            .inner
            .pending_binds
            .read()
            .map(|p| p.iter().map(|a| a.to_string()).collect())
            .unwrap_or_default();
        body["release"] = lucidos_gateway_base::LUCIDOS_RELEASE.into();
        body["workspaces"] = count.into();
        body["pending_binds"] = pending.into();
    }
    axum::Json(body)
}

/// A random id for this gateway process, new on every boot.
///
/// A probe that reads this id back through some address has reached this very
/// gateway, not another one on the same machine or network.
pub(crate) fn instance_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::io::Read as _;
        let mut buf = [0u8; 16];
        let random = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf));
        if random.is_err() {
            // Still unique per boot on this machine, which is what a probe compares.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            buf = (nanos ^ u128::from(std::process::id())).to_be_bytes();
        }
        buf.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// Everything not handled by a gateway route:
///   * `/`, the smart root: redirect to a sole workspace, else the picker.
///   * `/~/…`, the picker shell and its assets, under the sigil namespace.
///   * `/<slug>/…`, proxied to the matching engine.
async fn fallback(State(state): State<GatewayState>, mut req: axum::extract::Request) -> Response {
    let path = req.uri().path().to_string();
    crate::oauth_callback::note_browser(&mut req);

    if path.starts_with("/~preview/") {
        let Some((key, slug)) = crate::frontend_preview::route(&path) else {
            return axum::http::StatusCode::NOT_FOUND.into_response();
        };
        if key != lucidos_gateway_stamp::frontend_preview::key(state.gateway_id()) {
            return crate::relay::preview(&state, key, slug, req).await;
        }
        return serve_frontend_preview(&state, slug, &format!("/{slug}/"), req).await;
    }

    if path == "/" {
        // Exactly one workspace drops the user straight in. `/` is public, so
        // only a credentialed caller learns the slug that redirect names.
        if state.authorize_request(&req) == auth::Authorization::Unauthorized {
            return serve_pairing_shell(&state);
        }
        if let Some(slug) = state.sole_workspace() {
            return redirect(&format!("/{slug}/"));
        }
        return serve_picker_shell(&state);
    }

    if path == format!("/{SIGIL}") {
        return redirect(&format!("/{SIGIL}/"));
    }
    if let Some(rest) = path.strip_prefix(&format!("/{SIGIL}/")) {
        return serve_sigil(&state, rest, req).await;
    }

    let slug = path.trim_start_matches('/').split('/').next().unwrap_or("");
    // `@` never appears in a slug, so a remote route shadows no local one.
    if let Some((remote_slug, name)) = crate::relay::remote_route(slug) {
        return crate::relay::relay(&state, remote_slug, name, req).await;
    }
    let prefix = format!("/{slug}/");
    serve_workspace(&state, slug, &prefix, req).await
}

pub(crate) async fn serve_frontend_preview(
    state: &GatewayState,
    slug: &str,
    prefix: &str,
    req: axum::extract::Request,
) -> Response {
    let workspace = state.inner.registry.lock().unwrap().get(slug).cloned();
    let Some(workspace) = workspace else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let socket = workspace
        .resolve_dir(state.app_data())
        .join(".lucidos/frontend-preview/vite.sock");
    crate::frontend_preview::serve(state, &socket, prefix, req).await
}

/// Serve `/<slug>/…` from that workspace's engine, with `prefix` as the path
/// the browser sees it under: `/<slug>/` here, `/<slug>@<name>/` when relayed.
///
/// The one exception is the manifest: a gateway-fronted install must cover the
/// whole gateway origin, not only the workspace, or switching workspaces
/// leaves the installed PWA's scope.
pub(crate) async fn serve_workspace(
    state: &GatewayState,
    slug: &str,
    prefix: &str,
    req: axum::extract::Request,
) -> Response {
    if classify_navigation(&req) == Navigation::Document
        && req
            .extensions()
            .get::<auth::AuthenticatedDevice>()
            .is_some()
    {
        if let Err(error) = state.record_workspace_navigation(slug).await {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not persist workspace open: {error}"
            );
        }
    }
    if state.snapshot_restore_blocks(slug) {
        let cleanup_failure = state.cleanup_failure(slug);
        if let Some(message) = cleanup_failure.or_else(|| state.snapshot_restore_failure(slug)) {
            match classify_navigation(&req) {
                Navigation::Document => return proxy::failed_page(message),
                Navigation::Frame => return proxy::frame_failed_page(),
                Navigation::Other => {}
            }
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "error": message, "reason": if cleanup_failure.is_some() {
                        "workspace_cleanup_needs_attention"
                    } else { "snapshot_restore_needs_attention" }
                })),
            )
                .into_response();
        }
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(
                serde_json::json!({"error":"workspace_restoring","reason":"workspace_restoring"}),
            ),
        )
            .into_response();
    }
    let path = req.uri().path().to_string();
    let rest = path
        .trim_start_matches('/')
        .split_once('/')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if (rest.starts_with("app/") || rest == "app") && is_service_worker_request(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            "Service workers are not allowed under /app/.",
        )
            .into_response();
    }
    let terminal_page = |failure: lucidos_gateway_base::boot_failure::BootFailure,
                         nav: Navigation| {
        if nav == Navigation::Frame {
            proxy::frame_failed_page()
        } else if req
            .extensions()
            .get::<auth::AuthenticatedDevice>()
            .is_some()
            && req
                .extensions()
                .get::<crate::gateway_protocol::AuthenticatedGateway>()
                .is_none()
        {
            proxy::boot_failure_page(&failure.message(), slug)
        } else {
            proxy::failed_page(&failure.message())
        }
    };
    match state.route(slug) {
        Some(engine) => {
            if rest == "manifest.json" {
                return serve_workspace_manifest(state, prefix);
            }
            // A document navigation to a workspace stuck past
            // [`BOOT_ESCAPE_BUDGET`] escapes to the manual "Back to workspaces"
            // page. An alive-but-unreachable engine is never marked
            // `Unhealthy`, so the time budget is the only honest signal.
            // A frame gets the quiet page for the same state, at the same
            // cadence. Other traffic still proxies, and the frontend owns its
            // own disconnected recovery.
            let navigation = classify_navigation(&req);
            if navigation != Navigation::Other {
                let frame = navigation == Navigation::Frame;
                // A TERMINAL failure outranks the time budget, because we
                // already know this workspace will never come up. A RETRYING one
                // does not land here: it renders as the ordinary splash label
                // below, keeping the auto-refresh that carries the user in the
                // moment an attempt succeeds.
                if let Some(failure) = state.boot_failure(slug).filter(|f| f.is_terminal()) {
                    return terminal_page(failure, navigation);
                }
                if boot_window_stalled(state.boot_elapsed(slug)) {
                    return if frame {
                        proxy::frame_stalled_page()
                    } else {
                        proxy::stalled_page()
                    };
                }
            }
            // The route is set the instant `bring_up` spawns the engine, while
            // it is still Booting. So a cold-open navigation lands HERE rather
            // than on the no-route branch below. The boot phase goes with it so
            // the proxy's connect-failure splash can narrate what the engine
            // reported. A transient restart has no phase set.
            let boot_label = state.boot_splash_label(slug);
            let stamp_key = state.stamp_key(slug);
            let relayed = req
                .extensions()
                .get::<crate::gateway_protocol::AuthenticatedGateway>()
                .cloned();
            let paired = |id: &str| match &relayed {
                Some(gateway) => state.paired_gateways().contains(&gateway.pairing_id),
                None => state.device_is_paired(id),
            };
            proxy::proxy(
                &engine,
                slug,
                prefix,
                &boot_label,
                &proxy::Hop {
                    local_token: state.local_token(),
                    stamp_key: stamp_key.as_deref(),
                    connections: state.live_connections(),
                    still_paired: &paired,
                    approval_keys: Some(state.approval_keys()),
                },
                req,
            )
            .await
        }
        None => {
            // No live route. A registered-but-stopped workspace lazy-starts on
            // a document navigation and serves the boot window, whose
            // auto-refresh lands once the engine is healthy. Never lazy-start
            // on API, SSE, asset or service-worker traffic from an open tab.
            // Otherwise the picker's Stop shuts the engine down only for the
            // stopped app to resurrect it.
            //
            // `auth_api::enforce` lets an app asset past with no credential.
            // So a stopped and an unknown workspace answer it alike, naming no
            // slug, or a stranger could probe which slugs exist.
            if crate::auth_api::is_public_app_asset(&path) {
                return (StatusCode::NOT_FOUND, "no such workspace").into_response();
            }
            let registered = state.inner.registry.lock().unwrap().contains(slug);
            if registered {
                if rest == "manifest.json" {
                    return serve_workspace_manifest(state, prefix);
                }
                let navigation = classify_navigation(&req);
                // A frame waits for whoever starts the workspace, and lands
                // on its next reload after that.
                if navigation == Navigation::Frame {
                    return proxy::frame_starting_page();
                }
                // Never for a frame-capability URL, whatever it claims to
                // accept. `auth_api::enforce` lets one past the device gate.
                // So an unpaired caller could otherwise send one
                // `Accept: text/html` and start the engine the picker's Stop
                // just shut down.
                if navigation == Navigation::Document
                    && !crate::auth_api::path_carries_frame_capability(&path)
                {
                    // Kick the lazy-start in the background and return the boot
                    // window at once, rather than blocking this response on a
                    // multi-second provision and spawn. The page's auto-refresh
                    // lands once the engine is healthy.
                    let st = state.clone();
                    let id = slug.to_string();
                    tokio::spawn(async move { st.lazy_start(&id).await });
                    // Default until the background lazy-start records a phase.
                    // The page's poll picks up later phases.
                    return proxy::starting_page(&state.boot_splash_label(slug));
                }
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(WORKSPACE_STATE_HEADER, WORKSPACE_STOPPED)],
                    format!("workspace '{slug}' is stopped"),
                )
                    .into_response();
            }
            // Unknown slug. On a document navigation, send the browser to the
            // picker list rather than a 404 dead-end: the PWA cold-start head
            // redirect opens the remembered workspace with no existence check,
            // so a since-deleted one must land somewhere recoverable. `?pick`
            // also makes that head redirect stand down, so the picker renders
            // its list instead of bouncing back here in a loop. Non-document
            // traffic still gets a 404.
            if classify_navigation(&req) == Navigation::Document {
                return redirect(&format!("/{SIGIL}/?pick"));
            }
            (StatusCode::NOT_FOUND, format!("unknown workspace '{slug}'")).into_response()
        }
    }
}

/// Who may delete a registered workspace directly, outside a cleanup batch.
pub(crate) enum DeleteAuthority<'a> {
    /// A harness proving its ephemeral owner token, confirming by name.
    OwnerToken {
        confirm: Option<&'a str>,
        owner_token: Option<&'a str>,
    },
    /// An agent thread through the workspace broker.
    Agent(registry::CreatedBy),
}

impl DeleteAuthority<'_> {
    /// Checked against the entry read under the workspace lock.
    pub(crate) fn authorize(
        self,
        ws: &Workspace,
    ) -> Result<lucidos_gateway_base::cleanup_audit::Actor, ApiError> {
        match self {
            Self::OwnerToken {
                confirm,
                owner_token,
            } => {
                if !owner_token.is_some_and(|t| ws.cleanup.permits_owner(t)) {
                    return Err(ApiError::forbidden(
                        "direct workspace deletion requires its harness owner token",
                    ));
                }
                if confirm.is_none_or(|c| c != ws.name) {
                    return Err(ApiError::bad_request(
                        "confirmation does not match the workspace name",
                    ));
                }
                Ok(lucidos_gateway_base::cleanup_audit::Actor::Owner {
                    workspace_id: ws.id.clone(),
                })
            }
            Self::Agent(caller) => {
                if caller.workspace_id == ws.id {
                    return Err(ApiError::conflict(
                        "the broker refuses to delete the calling workspace",
                    ));
                }
                refuse_unless_machine_made(ws, "delete")?;
                Ok(lucidos_gateway_base::cleanup_audit::Actor::Agent {
                    workspace_id: caller.workspace_id,
                    thread_id: caller.thread_id,
                })
            }
        }
    }
}

/// The broker's half of the verb split: agents delete and restore only
/// machine-made workspaces.
pub(crate) fn refuse_unless_machine_made(ws: &Workspace, verb: &str) -> Result<(), ApiError> {
    if ws.cleanup.origin.is_machine_made() {
        return Ok(());
    }
    Err(ApiError::forbidden(format!(
        "an agent may {verb} only a workspace with origin agent, demo, eval or e2e, \
         and '{}' has origin {}",
        ws.id,
        serde_json::to_value(ws.cleanup.origin)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    )))
}

/// The refusal when a create, rename or restore asks for a display name another
/// workspace already carries.
///
/// It quotes the existing name AS STORED rather than what the user typed. The
/// match is case- and space-insensitive, so "PersonAAA" must come back as the
/// "personaaa" they can see in the list.
fn name_taken_message(existing_name: &str) -> String {
    format!("You already have a workspace called \"{existing_name}\". Choose a different name.")
}

/// Refuse a NEW workspace id whose database name Postgres would cut. Create,
/// restore and a first adopt mint ids, so all three call this before `reg.add`.
fn refuse_an_id_postgres_would_truncate(name: &str, id: &str) -> Result<(), ApiError> {
    let limit = lucidos_gateway_storage::postgres::MAX_NEW_WORKSPACE_ID_BYTES;
    if id.len() <= limit {
        return Ok(());
    }
    Err(ApiError::bad_request(format!(
        "\"{name}\" gives the address /{id}/, which is {} characters long. A workspace \
         address can have at most {limit}. Choose a shorter name.",
        id.len()
    )))
}

/// Do these two display names count as the same one? Trimmed and
/// case-insensitive, matching [`Registry::find_by_display_name`], so an
/// in-flight restore's reservation compares the way a registered name does.
fn names_match(reserved: &Option<String>, name: &str) -> bool {
    reserved
        .as_deref()
        .is_some_and(|r| lucidos_gateway_constants::display_names_match(r, name))
}

/// The refusal when the name is not in the registry yet but a running restore is
/// about to commit it. Distinct wording from [`name_taken_message`] because
/// there is no workspace to point at yet, and because waiting is a real option.
fn name_being_restored_message(name: &str) -> String {
    format!(
        "A restore in progress is already creating a workspace called \"{name}\". \
         Choose a different name, or wait for it to finish."
    )
}

/// The refusal when a restore asks for an address another workspace already
/// holds.
///
/// It names the workspace AS THE PICKER LISTS IT and states the address they
/// collide on. Those are two different strings the moment anyone renames
/// anything, because the address is frozen at create time. Naming a workspace
/// no row on screen carries is unanswerable for the user. Mirrors what the
/// picker predicts client-side, so the two checks cannot tell different
/// stories.
fn address_taken_message(slug: &str, existing_name: &str) -> String {
    format!(
        "The address /{slug}/ is already taken by \"{existing_name}\". \
         Choose a different name, or delete that workspace first."
    )
}

fn address_points_elsewhere_message(slug: &str, registered: &Path, requested: &Path) -> String {
    format!(
        "The address /{slug}/ is already registered at {}, not {}. \
         Rename one of the directories, or delete that workspace first.",
        registered.display(),
        requested.display()
    )
}

fn same_path(a: &Path, b: &Path) -> bool {
    let resolve = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(a) == resolve(b)
}

/// What [`GatewayState::boot_all`] does with one registered workspace.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BootAction {
    /// Somebody asked for this workspace to be running, so provision it, start
    /// it, and keep it running.
    Start,
    /// Nobody asked, and an engine is answering anyway. Adopt it.
    Adopt,
    /// Leave it stopped. It stays listed, and lazy-starts on an open.
    Leave,
}

/// Which of the three [`GatewayState::boot_all`] owes this workspace.
///
/// The two asks are different questions. `restore` is a workspace the last
/// teardown stopped (see [`lucidos_gateway_base::next_boot`]), and `autostart` is the user's
/// boot posture. A restore does NOT consult `autostart`: a restart must return
/// what it took, whatever the flag says.
///
/// An engine that outlived the gateway is neither. One a gateway spawned is
/// brought up as ours, so the idle re-key gives it a key this gateway holds.
/// One another starter launched is adopted rather than taken over. Taking it
/// would hand every eval arm and every e2e engine a gateway-spawned
/// replacement on the next gateway restart (ADR 0101).
fn boot_action(ws: &Workspace, found: FoundEngine, restore: &HashSet<String>) -> BootAction {
    if restore.contains(&ws.id) || ws.autostart {
        return BootAction::Start;
    }
    match found {
        FoundEngine::AGatewaysOwn => BootAction::Start,
        FoundEngine::AnotherStarters => BootAction::Adopt,
        FoundEngine::None => BootAction::Leave,
    }
}

/// Whether a gateway-spawned engine found at boot must lose any inherited stamp
/// key. An engine older than the https loopback calls this gateway over plain
/// http and gets a 301. Keyless, it is respawned by the idle re-key (see
/// docs/temporary-measures.md, "Respawn engines older than the https loopback").
fn keyless_until_respawned(found: FoundEngine, calls_gateway_over_tls: bool) -> bool {
    found == FoundEngine::AGatewaysOwn && !calls_gateway_over_tls
}

/// What answers on a registered workspace's port when the gateway boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoundEngine {
    None,
    /// A healthy engine that says a gateway spawned it.
    AGatewaysOwn,
    /// A healthy engine some other starter launched.
    AnotherStarters,
}

/// What a request loads, as far as the boot window cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Navigation {
    /// A top-level page load. Only this wakes a stopped workspace, and only
    /// this gets the full-screen boot pages.
    Document,
    /// A widget or app frame inside a page that is already open. It gets the
    /// quiet frame pages, and never wakes a workspace.
    Frame,
    /// Background traffic from an open tab: API fetches, SSE reconnects,
    /// service-worker requests, assets. Waking a workspace for one would mean
    /// "Stop" cannot stick.
    Other,
}

fn classify_navigation(req: &axum::extract::Request) -> Navigation {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return Navigation::Other;
    }

    let headers = req.headers();
    if crate::auth_api::is_nested_frame(headers) {
        return Navigation::Frame;
    }
    if is_top_level_page_load(headers) {
        Navigation::Document
    } else {
        Navigation::Other
    }
}

fn is_service_worker_request(headers: &axum::http::HeaderMap) -> bool {
    headers.contains_key("service-worker")
        || headers
            .get("sec-fetch-dest")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("serviceworker"))
}

fn is_top_level_page_load(headers: &axum::http::HeaderMap) -> bool {
    let header_eq = |name: &str, expected: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case(expected))
            .unwrap_or(false)
    };
    if header_eq("sec-fetch-mode", "navigate") || header_eq("sec-fetch-dest", "document") {
        return true;
    }

    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|accept| {
            accept.split(',').any(|part| {
                matches!(
                    part.trim().split(';').next(),
                    Some("text/html" | "application/xhtml+xml")
                )
            })
        })
        .unwrap_or(false)
}

/// Serve a path under the sigil namespace, where `rest` is the path AFTER
/// `/~/`. A real bundled asset streams from `static_dir`, and anything else
/// falls back to the picker shell.
async fn serve_sigil(state: &GatewayState, rest: &str, req: axum::extract::Request) -> Response {
    let Some(dir) = state.inner.static_dir.clone() else {
        return (StatusCode::NOT_FOUND, "no frontend configured").into_response();
    };
    // A's installed worker supplies push for the remote scope. B never serves
    // these bytes, and the browser receives permission for exactly that scope.
    if rest == "sw.js" && req.uri().query().is_some() {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let Ok(query) = reqwest::Url::parse(&format!(
            "http://worker.invalid/?{}",
            req.uri().query().unwrap()
        )) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let pairs: Vec<_> = query.query_pairs().collect();
        let route = match pairs.as_slice() {
            [(name, route)]
                if name == "workspace" && crate::relay::remote_route(route).is_some() =>
            {
                route
            }
            _ => return StatusCode::BAD_REQUEST.into_response(),
        };
        let bytes = match std::fs::read(dir.join("sw.js")) {
            Ok(bytes) => bytes,
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "installed worker is unavailable",
                )
                    .into_response()
            }
        };
        return Response::builder()
            .header(header::CONTENT_TYPE, "application/javascript")
            .header(header::CACHE_CONTROL, "no-store")
            .header("service-worker-allowed", format!("/{route}/"))
            .body(if req.method() == Method::HEAD {
                Body::empty()
            } else {
                Body::from(bytes)
            })
            .unwrap();
    }
    if rest == "remote-client" {
        let target = req.uri().query().and_then(|query| {
            reqwest::Url::parse(&format!("http://entry.invalid/?{query}"))
                .ok()?
                .query_pairs()
                .find(|(key, _)| key == "target")
                .map(|(_, value)| value.into_owned())
        });
        let Some(target) = target.filter(|target| {
            let path = target.split('?').next().unwrap_or_default();
            let mut parts = path.strip_prefix('/').unwrap_or_default().splitn(2, '/');
            crate::relay::remote_route(parts.next().unwrap_or_default()).is_some()
                && parts.next().is_some_and(|rest| {
                    matches!(rest, "" | "index.html")
                        || crate::remote_browser::is_standalone_app_entry_path(rest)
                })
        }) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let target_json = serde_json::to_string(&target)
            .unwrap()
            .replace('<', "\\u003c");
        return proxy::client_upgrade_page(&format!(
            "{REMOTE_CLIENT_UPGRADE}\nwindow.lucidosRemoteClientReady.then(function(){{location.replace({target_json}+location.hash)}}).catch(function(error){{function report(){{document.querySelector('.boot-splash-status').textContent=error.message}}if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',report);else report()}});"
        ));
    }
    // Serving the raw `dist/index.html` here would carry no base tag, so the
    // bundle would render the app rather than the picker. Mirrors the engine's
    // own `serve_frontend` index special-case.
    if rest.is_empty() || rest == "index.html" {
        return serve_picker_entry(state, &req);
    }
    // The PWA manifest needs a picker-specific re-stamp (see
    // `serve_picker_manifest`), so it must NOT be served verbatim.
    if rest == "manifest.json" {
        return serve_picker_manifest(state, pairing_qr::pairing_token_in_query(req.uri().query()));
    }
    // Reconstruct the request with the sigil stripped so `ServeDir` resolves
    // the asset against `static_dir`.
    let query = req.uri().query();
    let stripped = match query {
        Some(q) => format!("/{rest}?{q}"),
        None => format!("/{rest}"),
    };
    let (mut parts, body) = req.into_parts();
    parts.uri = match Uri::try_from(stripped) {
        Ok(u) => u,
        Err(_) => return (StatusCode::BAD_REQUEST, "bad path").into_response(),
    };
    let asset_req = axum::extract::Request::from_parts(parts, body);

    let state = state.clone();
    let service = ServeDir::new(&dir).fallback(tower::service_fn(move |req| {
        std::future::ready(Ok::<_, std::convert::Infallible>(serve_picker_entry(
            &state, &req,
        )))
    }));
    service.oneshot(asset_req).await.unwrap().map(Body::new)
}

fn remote_starting(state: &GatewayState, slug: &str) -> Response {
    if let Some(failure) = state.boot_failure(slug).filter(|f| f.is_terminal()) {
        return (StatusCode::SERVICE_UNAVAILABLE, failure.message()).into_response();
    }
    if boot_window_stalled(state.boot_elapsed(slug)) {
        return (
            StatusCode::GATEWAY_TIMEOUT,
            "Remote workspace startup stalled. Retry from the workspace picker.",
        )
            .into_response();
    }
    (
        StatusCode::ACCEPTED,
        axum::Json(crate::remote_browser::RemoteStartup {
            label: state.boot_splash_label(slug),
        }),
    )
        .into_response()
}

pub(crate) async fn engine_client_contract(
    state: &GatewayState,
    slug: &str,
    open: bool,
) -> Response {
    let Some(engine) = state.route(slug) else {
        if !state.inner.registry.lock().unwrap().contains(slug) {
            return StatusCode::NOT_FOUND.into_response();
        }
        if open {
            let response = remote_starting(state, slug);
            if response.status() == StatusCode::ACCEPTED {
                let st = state.clone();
                let id = slug.to_string();
                tokio::spawn(async move { st.lazy_start(&id).await });
            }
            return response;
        }
        return engine_stopped();
    };
    match engine_contract(state, slug, engine, true).await {
        Ok(contract) => axum::Json(contract).into_response(),
        Err((StatusCode::SERVICE_UNAVAILABLE, _)) if open && state.boot_elapsed(slug).is_some() => {
            remote_starting(state, slug)
        }
        Err((status, contract)) => contract_refusal(status, contract),
    }
}

/// B's check of the contracts A signed into a relayed request, against this
/// gateway and the running engine. `None` admits it. Never starts an engine.
pub(crate) async fn bound_contract_refusal(
    state: &GatewayState,
    slug: &str,
    signed: impl FnOnce(&str) -> bool,
) -> Option<Response> {
    let Some(engine) = state.route(slug) else {
        if !state.inner.registry.lock().unwrap().contains(slug) {
            return Some(StatusCode::NOT_FOUND.into_response());
        }
        return Some(engine_stopped());
    };
    match engine_contract(state, slug, engine, false).await {
        Ok(engine) => {
            let binding = crate::remote_browser::contract_binding(
                &crate::remote_browser::contract(),
                &engine,
            );
            (!signed(&binding))
                .then(|| crate::remote_browser::PeerContractMismatch::response(Some(engine), true))
        }
        Err((status, contract)) => Some(contract_refusal(status, contract)),
    }
}

fn engine_stopped() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(WORKSPACE_STATE_HEADER, WORKSPACE_STOPPED)],
        "workspace engine is not running",
    )
        .into_response()
}

fn contract_refusal(
    status: StatusCode,
    contract: Option<crate::remote_browser::ClientContract>,
) -> Response {
    match status {
        StatusCode::UPGRADE_REQUIRED => {
            crate::remote_browser::PeerContractMismatch::response(contract, false)
        }
        StatusCode::GATEWAY_TIMEOUT => {
            (status, "workspace engine client contract timed out").into_response()
        }
        _ => (status, "workspace engine client contract is unavailable").into_response(),
    }
}

/// `engine`'s client contract: live when `fresh`, else as last seen in this
/// engine boot. Only a supported contract is kept.
async fn engine_contract(
    state: &GatewayState,
    slug: &str,
    engine: EngineAddress,
    fresh: bool,
) -> Result<
    crate::remote_browser::ClientContract,
    (StatusCode, Option<crate::remote_browser::ClientContract>),
> {
    let known = || state.inner.engine_contracts.read().ok()?.get(slug).cloned();
    if let Some(contract) = known().filter(|_| !fresh) {
        return Ok(contract);
    }
    let probe = async {
        let request = axum::extract::Request::builder()
            .uri("/api/v1/health")
            .body(Body::empty())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let response = lucidos_gateway_base::engine_hop::send(
            &engine,
            request,
            lucidos_gateway_base::engine_hop::Credential::None,
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if !response.status().is_success() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let bytes = axum::body::to_bytes(
            Body::new(response.into_body()),
            crate::remote_browser::MAX_CLIENT_HEALTH_BYTES,
        )
        .await
        .map_err(|_| StatusCode::UPGRADE_REQUIRED)?;
        let health: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::UPGRADE_REQUIRED)?;
        crate::remote_browser::advertised_contract(&health).ok_or(StatusCode::UPGRADE_REQUIRED)
    };
    let contract = tokio::time::timeout(crate::peer_connection::PEER_TIMEOUT, probe)
        .await
        .unwrap_or(Err(StatusCode::GATEWAY_TIMEOUT))
        .map_err(|status| (status, None))
        .and_then(|c| {
            if c.supports_engine() {
                Ok(c)
            } else {
                Err((StatusCode::UPGRADE_REQUIRED, Some(c)))
            }
        });
    if let Ok(mut known) = state.inner.engine_contracts.write() {
        match &contract {
            Ok(c) => known.insert(slug.to_string(), c.clone()),
            Err(_) => known.remove(slug),
        };
    }
    contract
}

/// The head tags every remote workspace shell carries, plus `extra`.
pub(crate) fn remote_shell_tags(state: &GatewayState, route: &str, extra: &str) -> String {
    format!(
        "<base href=\"{route}/\"><meta name=\"lucidos-gateway-port\" content=\"{}\"><meta name=\"lucidos-workspace-id\" content=\"{}\"><meta name=\"lucidos-remote-client\" content=\"1\">{extra}",
        state.gateway_port(),
        route.trim_start_matches('/')
    )
}

/// A served remote shell: `html` stamped with `tags`, never cached.
pub(crate) fn remote_shell_response(html: &str, tags: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        inject_head_tags(html, tags),
    )
        .into_response()
}

/// A page load that has not retired the old trusted remote client goes
/// through `/~/remote-client` first.
pub(crate) fn remote_client_migration(req: &axum::extract::Request) -> Option<Response> {
    let migrated = lucidos_gateway_base::auth::cookie_pairs(req.headers())
        .any(|(name, value)| name == "lucidos-remote-client" && value == "1");
    (crate::auth_api::is_top_level_navigation(req.headers()) && !migrated).then(|| {
        redirect(&format!(
            "/~/remote-client?target={}",
            urlencoding::encode(
                req.uri()
                    .path_and_query()
                    .map_or("/", |value| value.as_str())
            )
        ))
    })
}

/// This gateway's installed shell for a remote workspace. `unavailable` names
/// the peer whose own client trusted pairing could not serve.
pub(crate) fn installed_remote_shell(
    state: &GatewayState,
    route: &str,
    unavailable: Option<&str>,
) -> Response {
    let installed = state.inner.static_dir.as_ref().and_then(|dir| {
        let inventory = crate::remote_browser::InstalledClient::load(dir)?;
        std::fs::read_to_string(dir.join("index.html"))
            .ok()
            .filter(|html| inventory.verifies("index.html", html.as_bytes()))
    });
    let Some(html) = installed else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "installed frontend is unavailable",
        )
            .into_response();
    };
    let extra = unavailable.map_or(String::new(), |name| {
        format!("<meta name=\"{PEER_CLIENT_UNAVAILABLE_META}\" content=\"{name}\">")
    });
    remote_shell_response(&html, &remote_shell_tags(state, route, &extra))
}

/// Names the peer whose client a trusted pairing serves.
pub(crate) const PEER_CLIENT_META: &str = "lucidos-peer-client";
/// Names the peer whose client a trusted pairing could not serve.
pub(crate) const PEER_CLIENT_UNAVAILABLE_META: &str = "lucidos-peer-client-unavailable";

/// A remote workspace uses only this gateway's installed frontend inventory.
/// Asset misses never fall through to the peer or to an HTML shell.
pub(crate) async fn serve_remote_client(
    state: &GatewayState,
    route: &str,
    rest: &str,
    req: axum::extract::Request,
    unavailable: Option<&str>,
) -> Response {
    let Some(dir) = state.inner.static_dir.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "this gateway has no installed frontend",
        )
            .into_response();
    };
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = rest
        .split('?')
        .next()
        .unwrap_or_default()
        .trim_start_matches('/');
    let Some(inventory) = crate::remote_browser::InstalledClient::load(dir) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "installed client inventory is unavailable; rebuild or upgrade this gateway",
        )
            .into_response();
    };
    if path.is_empty() || path == "index.html" {
        if let Some(redirect) = remote_client_migration(&req) {
            return redirect;
        }
        return installed_remote_shell(state, route, unavailable);
    }
    if path == "manifest.json" {
        return serve_workspace_manifest(state, &format!("{route}/"));
    }
    if path == "sw.js"
        || path.split('/').any(|part| part.starts_with('.'))
        || !inventory.contains(path)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Verify the exact bytes returned, rather than checking a file then opening
    // it again after an installed-generation swap. Conditional/range requests
    // intentionally receive a complete verified asset.
    let asset_request = match axum::extract::Request::builder()
        .uri(format!("/{path}"))
        .body(Body::empty())
    {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let response = match ServeDir::new(dir).oneshot(asset_request).await {
        Ok(response) if response.status() == StatusCode::OK => response,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(Body::new(body), 32 * 1024 * 1024).await {
        Ok(bytes) if inventory.verifies(path, &bytes) => bytes,
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "installed client asset does not match its inventory",
            )
                .into_response()
        }
    };
    parts
        .headers
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    parts.headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Response::from_parts(
        parts,
        if req.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from(bytes)
        },
    )
}

fn serve_picker_entry(state: &GatewayState, req: &axum::extract::Request) -> Response {
    match state.authorize_request(req) {
        auth::Authorization::Unauthorized => serve_pairing_shell(state),
        _ => serve_picker_shell(state),
    }
}

/// Serve the picker shell: `index.html` from `static_dir` with `<base
/// href="/~/">` stamped in, so the bundle's relative asset refs resolve under
/// the sigil namespace (and `main.tsx` recognises the picker context).
fn serve_picker_shell(state: &GatewayState) -> Response {
    serve_stamped_picker_shell(state, false)
}

/// The picker shell, optionally stamped as the pairing screen.
///
/// One reader for one file, because the pairing screen IS the picker document
/// plus a marker. Splitting them would leave two places to keep the base href
/// and the error handling in step.
fn serve_stamped_picker_shell(state: &GatewayState, pairing: bool) -> Response {
    let Some(dir) = state.inner.static_dir.as_ref() else {
        return (StatusCode::NOT_FOUND, "no frontend configured").into_response();
    };
    let index = dir.join("index.html");
    let html = match std::fs::read_to_string(&index) {
        Ok(h) => h,
        Err(e) => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] picker index read failed ({}): {}",
                index.display(),
                e
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "picker unavailable").into_response();
        }
    };
    let manifest_source = read_gateway_manifest(dir);
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        stamp_picker_shell(&html, pairing, &manifest_source),
    )
        .into_response()
}

/// A-owned retirement code, embedded independently of installed client assets.
const REMOTE_CLIENT_UPGRADE: &str =
    include_str!("../../lucidos-app/public/remote-client-upgrade.js");

/// Stamp the picker base, retirement gate, pairing marker and install template.
fn stamp_picker_shell(html: &str, pairing: bool, manifest_source: &str) -> String {
    let mut tags = format!("<base href=\"/{SIGIL}/\"><script>{REMOTE_CLIENT_UPGRADE}</script>");
    if pairing {
        tags.push_str(&format!(
            "<meta name=\"{PAIRING_SHELL_META_NAME}\" content=\"1\">"
        ));
    }
    // The fragment is invisible to the server. Supply a credential-free template
    // on every picker shell; the first head script builds the install manifest.
    let template = gateway_manifest_json(manifest_source, "/~/", "/~/").replace('<', "\\u003c");
    tags.push_str(&format!(
        "<script type=\"application/json\" id=\"lucidos-pairing-manifest\">{template}</script>"
    ));
    inject_head_tags(html, &tags)
}

/// Tells the service worker to show the pairing response without caching it.
pub(crate) const PAIRING_SHELL_HEADER: &str = "x-lucidos-pairing";

/// Names the 503 a registered-but-stopped workspace gives non-document traffic,
/// so an open window can tell "stopped" from a network fault and offer Start.
/// Its value is [`WORKSPACE_STOPPED`]. The frontend mirrors both
/// (`api/client/_core.ts`).
pub(crate) const WORKSPACE_STATE_HEADER: &str = "x-lucidos-workspace-state";
pub(crate) const WORKSPACE_STOPPED: &str = "stopped";

/// Marks the DOCUMENT as the pairing screen, for script that runs before the
/// bundle. The header above marks the RESPONSE, which only the service worker
/// can read.
///
/// The cold-start fast path in `index.html` is exactly such a script. It
/// redirects to the remembered workspace on any document whose base href is the
/// sigil, which is every picker document. This screen is served in place at the
/// url asked for, so without the marker that redirect lands right back here.
/// Measured at ~320 navigations per second before this existed.
///
/// Stamped beside the base href, hence ahead of every inline script in `<head>`.
/// The readers are `index.html` and `utils/pairingShell.ts`, which match on this
/// name. A test below pins the document's copy to this one.
pub(crate) const PAIRING_SHELL_META_NAME: &str = "lucidos-pairing";

/// The pairing screen, served AT the URL an unpaired caller asked for.
///
/// # Why in place, rather than a redirect to `/~/`
///
/// An unpaired PWA cannot update its service worker: `/<slug>/sw.js` is not
/// public, so the check gets 401 and the worker on the device keeps running.
/// This has to work against the worker already out there.
///
/// `networkFirstShell` keeps a response only when `response.ok &&
/// !response.redirected`, and serves its cached workspace shell otherwise. A
/// 307 fails both halves, which is how an unpaired PWA boots a stale app that
/// 401s every call. A 200 passes, so today's worker renders this instead.
///
/// No new public path is needed: the shell's `<base href="/~/">` keeps its
/// assets under the sigil namespace. Rest:
/// `docs/plans/2026-08-19-nobody-is-stranded-by-the-pairing-update.md`.
/// Legacy query input remains accepted; new fragment input stays in the browser.
pub(crate) fn serve_pairing_shell(state: &GatewayState) -> Response {
    let mut response = serve_stamped_picker_shell(state, true);
    // Keep missing or unreadable frontend errors eligible for the worker's fallback.
    if response.status().is_success() {
        let headers = response.headers_mut();
        headers.insert(PAIRING_SHELL_HEADER, HeaderValue::from_static("1"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// Serve the picker's PWA manifest, re-stamped from the bundled one so the
/// installed picker keeps workspace navigation inside the standalone PWA.
///
/// The bundled manifest declares `start_url` and `scope` as `"."`. Here that
/// would scope the installed PWA to `/~/` alone, so tapping a workspace would
/// navigate out of scope and open a browser.
///
/// # `pair_code` is how an iOS home-screen app pairs itself
///
/// iOS gives a home-screen app its own storage container, so pairing in Safari
/// never reaches it. `start_url` is one of the two channels that do cross:
/// install from a page carrying a code and the app launches at
/// `/~/#pair=<code>`, which `PairingGate` already seeds itself from.
///
/// `id` is deliberately NOT varied by the code. It is the installation's
/// identity, so a per-code `id` would read as a different app and could install
/// a second icon. Only the launch URL moves.
///
/// This answers the same body for a code that was never minted, so it is no
/// oracle for whether one is live. It is a public path, and the caller is
/// handed back only what the caller sent.
fn serve_picker_manifest(state: &GatewayState, pair_code: Option<&str>) -> Response {
    serve_gateway_manifest(state, &picker_start_url(pair_code), &format!("/{SIGIL}/"))
}

/// Pure: the picker's launch URL, carrying a pairing code when there is one.
fn picker_start_url(pair_code: Option<&str>) -> String {
    let picker = format!("/{SIGIL}/");
    match pair_code {
        Some(code) => format!("{picker}#{}={code}", pairing_qr::PAIR_PARAM),
        None => picker,
    }
}

/// Serve a gateway-fronted workspace's PWA manifest. Direct engine access keeps
/// the bundled relative manifest, and therefore a per-workspace scope. Gateway
/// access widens `scope` to `/` so in-app workspace switches stay inside the
/// PWA installed from the gateway's stable port.
fn serve_workspace_manifest(state: &GatewayState, workspace_url: &str) -> Response {
    serve_gateway_manifest(state, &picker_start_url(None), workspace_url)
}

fn serve_gateway_manifest(state: &GatewayState, start_url: &str, id: &str) -> Response {
    let Some(dir) = state.inner.static_dir.as_ref() else {
        return (StatusCode::NOT_FOUND, "no frontend configured").into_response();
    };
    let source = read_gateway_manifest(dir);
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        gateway_manifest_json(&source, start_url, id),
    )
        .into_response()
}

/// Read the optional manifest consistently for the endpoint and shell template.
fn read_gateway_manifest(dir: &std::path::Path) -> String {
    let path = dir.join("manifest.json");
    match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            // Degrade to a minimal valid manifest carrying the gateway scope,
            // so a missing one does not lose in-app navigation.
            lucidos_gateway_base::log_legacy!(
                "[Gateway] manifest read failed ({}): {}",
                path.display(),
                e
            );
            String::new()
        }
    }
}

/// Re-stamp a bundled manifest for a GATEWAY-served install: force `scope` to
/// `/` so the installed PWA covers the picker and every `/<slug>/` workspace.
/// The caller supplies `start_url` and `id`. Every other field is preserved
/// from the source, and relative icon refs stay relative to the manifest URL. A
/// malformed or empty source degrades to a minimal manifest.
fn gateway_manifest_json(source: &str, start_url: &str, id: &str) -> String {
    let mut manifest = serde_json::from_str::<serde_json::Value>(source)
        .ok()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    // Safe: `manifest` is an object by construction (parsed object or `{}`).
    let obj = manifest.as_object_mut().expect("manifest is an object");
    obj.insert("start_url".to_string(), serde_json::json!(start_url));
    obj.insert("scope".to_string(), serde_json::json!("/"));
    obj.insert("id".to_string(), serde_json::json!(id));
    manifest.to_string()
}

/// A `307 Temporary Redirect` to `location`.
fn redirect(location: &str) -> Response {
    Response::builder()
        .status(StatusCode::TEMPORARY_REDIRECT)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Insert `tags` as the first children of `<head>`. Falls back to prepending
/// when there is no `<head>`. Deliberately duplicates the engine's stamping
/// (ADR 0014 §1).
///
/// Two things ride on that position. A `<base>` there governs every relative
/// ref in the document. And every inline script in the head is parsed after
/// these tags, which is what lets one of them stand a script down.
/// `PAIRING_SHELL_META` is exactly that.
fn inject_head_tags(html: &str, tags: &str) -> String {
    if let Some(pos) = find_head_open_end(html) {
        let mut out = String::with_capacity(html.len() + tags.len());
        out.push_str(&html[..pos]);
        out.push_str(tags);
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{tags}{html}")
    }
}

/// Byte offset just past the opening `<head …>` tag, case-insensitively.
fn find_head_open_end(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<head")?;
    // Find the '>' that closes the opening tag.
    let close = lower[start..].find('>')? + start;
    Some(close + 1)
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Where a `reload_gateway` re-exec tells the new image which descriptor
/// still holds the owner lock.
const INHERITED_LOCK_FD_ENV: &str = "LUCIDOS_GATEWAY_LOCK_FD";

/// What the new image does with a workspace a re-exec hands over (ADR 0461).
/// Ordered so that [`merge_handover`] lets a restart win over a start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Handover {
    /// The workspace was stopped, so the new image starts it.
    Start,
    /// The workspace's engine runs, so the new image adopts and restarts it.
    Restart,
    /// The old image stopped the engine. Spawn behind its owner lock.
    Respawn,
}

impl Handover {
    const ALL: [Handover; 3] = [Handover::Start, Handover::Restart, Handover::Respawn];

    /// Where a `reload_gateway` re-exec names a workspace of this kind.
    fn arg_prefix(self) -> &'static str {
        match self {
            Handover::Start => "--start-workspace-after-reload=",
            Handover::Restart => "--restart-workspace-after-reload=",
            Handover::Respawn => "--respawn-workspace-after-reload=",
        }
    }
}

#[derive(Default)]
struct ReloadRequest {
    handover: BTreeMap<String, Handover>,
    drains: BTreeMap<String, stack::EngineDrain>,
}

impl ReloadRequest {
    fn merge(&mut self, handover: impl IntoIterator<Item = (String, Handover)>) {
        for (id, kind) in handover {
            let kind = if self.drains.contains_key(&id) {
                Handover::Respawn
            } else {
                kind
            };
            self.handover
                .entry(id)
                .and_modify(|previous| *previous = (*previous).max(kind))
                .or_insert(kind);
        }
    }

    fn respawn(&mut self, id: &str, drain: stack::EngineDrain) {
        self.drains.entry(id.to_owned()).or_insert(drain);
        self.handover.insert(id.to_owned(), Handover::Respawn);
    }

    fn cancel(&mut self, id: &str) {
        self.handover.remove(id);
    }
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct GatewayReloadMetadata {
    drains: BTreeMap<String, stack::EngineDrain>,
    binary: Option<ObservedGatewayBinary>,
}

/// How long a new image waits to adopt a handed-over engine, and how often it
/// looks. The engine is running, so its first probe normally adopts it.
const HANDOVER_ADOPT_WAIT: Duration = Duration::from_secs(30);
const HANDOVER_ADOPT_POLL: Duration = Duration::from_millis(500);

/// The argv a re-exec runs with: this image's own minus any earlier hand-over,
/// so a later reload never repeats it, plus one argument per handed-over id.
fn reload_args(
    current: impl IntoIterator<Item = String>,
    handover: &[(String, Handover)],
) -> Vec<String> {
    current
        .into_iter()
        .filter(|a| !Handover::ALL.iter().any(|k| a.starts_with(k.arg_prefix())))
        .chain(
            handover
                .iter()
                .map(|(id, kind)| format!("{}{id}", kind.arg_prefix())),
        )
        .collect()
}

/// The workspaces a re-exec handed this image, each with its kind.
fn handover_after_reload(args: impl IntoIterator<Item = String>) -> Vec<(String, Handover)> {
    args.into_iter()
        .filter_map(|a| {
            Handover::ALL.into_iter().find_map(|kind| {
                a.strip_prefix(kind.arg_prefix())
                    .map(|id| (id.to_string(), kind))
            })
        })
        .filter(|(id, _)| !id.is_empty())
        .collect()
}

/// The descriptor holding this gateway's owner lock, for `reload_gateway`.
#[cfg(unix)]
static OWNER_LOCK_FD: std::sync::OnceLock<std::os::fd::RawFd> = std::sync::OnceLock::new();

/// Take the lock descriptor a `reload_gateway` re-exec named, out of the env,
/// and make it close-on-exec again.
///
/// Both are a message to this image alone. Left in place, every child inherits
/// them, and so does every process below one. A daemon there would hold the
/// lock after this gateway exits. A gateway or test there would read a number
/// that names one of its own files. Call this before the first spawn, while
/// the process is still single-threaded, since it sets process env.
pub fn take_inherited_lock_fd() -> Option<String> {
    let value = std::env::var(INHERITED_LOCK_FD_ENV).ok();
    // SAFETY: single-threaded, per the contract above.
    unsafe {
        std::env::remove_var(INHERITED_LOCK_FD_ENV);
    }
    #[cfg(unix)]
    if let Some(fd) = value.as_deref().and_then(lock_fd_number) {
        // SAFETY: only sets one descriptor flag. Stdio is never a lock, so a
        // stale value cannot cut a child off from it.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    value
}

/// The descriptor a lock-fd value names. Stdio never holds the lock.
#[cfg(unix)]
fn lock_fd_number(value: &str) -> Option<std::os::fd::RawFd> {
    value.parse().ok().filter(|&fd| fd > 2)
}

/// Own the gateway data directory, or learn that another gateway does.
///
/// `None` means another live gateway holds the owner lock. Checking and taking
/// are one call, so two gateways launched together cannot both pass.
/// `inherited_fd` must be [`take_inherited_lock_fd`]'s value, or `None`.
fn claim_data_dir(
    app_data: &Path,
    inherited_fd: Option<&str>,
) -> Result<Option<lucidos_owner_lock::OwnerLock>, BoxError> {
    use lucidos_owner_lock::{gateway, OwnerLock};
    lucidos_home::ensure_storage_root(app_data)?;
    let lock_path = gateway::lock_path(app_data);
    let lock = match inherited_lock(&lock_path, inherited_fd)? {
        Some(lock) => lock,
        None => match OwnerLock::try_acquire(&lock_path)? {
            Some(lock) => lock,
            None => return Ok(None),
        },
    };
    lock.publish_pid(&gateway::pid_path(app_data))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd as _;
        let _ = OWNER_LOCK_FD.set(lock.as_raw_fd());
    }
    Ok(Some(lock))
}

/// The owner lock a `reload_gateway` re-exec carried across `exec`, when this
/// image is one.
///
/// Its open file still holds the lock, so taking it again cannot lose: not to
/// a rival gateway, and not to an engine child still holding a copy mid-exec.
/// A descriptor that is closed or names another file is left alone.
#[cfg(unix)]
fn inherited_lock(
    lock_path: &Path,
    inherited_fd: Option<&str>,
) -> std::io::Result<Option<lucidos_owner_lock::OwnerLock>> {
    use std::os::fd::{FromRawFd as _, IntoRawFd as _};
    use std::os::unix::fs::MetadataExt as _;
    let Some(fd) = inherited_fd.and_then(lock_fd_number) else {
        return Ok(None);
    };
    // SAFETY: F_GETFD only asks whether `fd` is open, and touches no memory.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Ok(None);
    }
    // SAFETY: `fd` is open, and only the exec carried it, so nothing else here
    // owns it. A value read from the env after boot breaks that: a file this
    // process opened can sit at the same number. Ownership is released again
    // below unless it is provably the lock file.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let (held, expected) = (file.metadata(), std::fs::metadata(lock_path));
    let same =
        matches!((&held, &expected), (Ok(h), Ok(e)) if (h.dev(), h.ino()) == (e.dev(), e.ino()));
    if !same {
        let _ = file.into_raw_fd();
        return Ok(None);
    }
    lucidos_owner_lock::OwnerLock::adopt(file)
}

#[cfg(not(unix))]
fn inherited_lock(
    _lock_path: &Path,
    _inherited_fd: Option<&str>,
) -> std::io::Result<Option<lucidos_owner_lock::OwnerLock>> {
    Ok(None)
}

/// Install graceful-stop handlers. The gateway exits on Ctrl+C / SIGUSR1 but
/// leaves the detached workspace engines running so a relaunch re-adopts them
/// (engine-statelessness). SIGTERM is ignored and its sender logged (same
/// rationale as the engine).
fn install_shutdown(handle: axum_server::Handle) {
    #[cfg(unix)]
    crate::stray_signal::install();
    tokio::spawn(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let usr1 = async {
            if let Ok(mut s) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
            {
                s.recv().await;
            }
        };
        #[cfg(not(unix))]
        let usr1 = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {},
            _ = usr1 => {},
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] shutting down (workspace engines left running for re-adoption)"
        );
        handle.graceful_shutdown(Some(Duration::from_secs(3)));
    });
}

/// Raise the file-descriptor limit. The gateway holds an inbound and an
/// outbound socket per proxied connection, and SSE streams are long-lived.
fn raise_fd_limit() {
    #[cfg(unix)]
    {
        use std::mem::MaybeUninit;
        // SAFETY: getrlimit/setrlimit with a valid resource + initialized struct.
        unsafe {
            let mut rlim = MaybeUninit::<libc::rlimit>::uninit();
            if libc::getrlimit(libc::RLIMIT_NOFILE, rlim.as_mut_ptr()) == 0 {
                let mut rlim = rlim.assume_init();
                if rlim.rlim_cur < 8192 {
                    rlim.rlim_cur = rlim.rlim_max.min(8192);
                    libc::setrlimit(libc::RLIMIT_NOFILE, &rlim);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "unauth_disclosure_tests.rs"]
mod unauth_disclosure_tests;

#[cfg(test)]
#[path = "snapshot_roundtrip_tests.rs"]
mod snapshot_roundtrip_tests;

#[cfg(test)]
#[path = "routing_topology_tests.rs"]
mod routing_topology_tests;

#[cfg(test)]
#[path = "workspace_relocation_wiring_tests.rs"]
mod workspace_relocation_wiring_tests;

#[cfg(test)]
#[path = "docker_switch_tests.rs"]
mod docker_switch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn the_main_listener_holds_both_halves_of_loopback() {
        let required = [SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0))];
        let listeners = bind_required_and_log(&required, 0, &tls::ListenerTls::Plain).unwrap();
        let port = listeners[0].local_addr().unwrap().port();
        if listeners.len() == 1 {
            return;
        }
        let squatter = std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port));
        assert_eq!(
            squatter.unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse,
            "a later program must not take [::1]:{port}"
        );
    }

    #[test]
    fn internal_fault_exit_classification_excludes_returned_errors_and_stop() {
        use std::os::unix::process::ExitStatusExt;
        for code in [0, 1, 2, 130, 138] {
            assert!(!is_internal_engine_exit(
                std::process::ExitStatus::from_raw(code << 8)
            ));
        }
        for signal in [libc::SIGTERM, libc::SIGUSR1, libc::SIGINT] {
            assert!(!is_internal_engine_exit(
                std::process::ExitStatus::from_raw(signal)
            ));
        }
        assert!(is_internal_engine_exit(std::process::ExitStatus::from_raw(
            101 << 8
        )));
        for signal in [
            libc::SIGABRT,
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGKILL,
        ] {
            assert!(is_internal_engine_exit(std::process::ExitStatus::from_raw(
                signal
            )));
        }
    }

    // ── Two gateways on one machine keep their auth state apart ─────────────

    /// The credential from a successful pairing, or a panic naming what came
    /// back instead. A rejected and a throttled attempt read differently, so a
    /// test must not collapse them into "not paired".
    fn paired_credential(outcome: PairingOutcome) -> String {
        match outcome {
            PairingOutcome::Paired(crate::server::PairedDevice { credential, .. }) => credential,
            PairingOutcome::Rejected => panic!("the code was refused"),
            PairingOutcome::LocalOnly => panic!("the short code was refused as public"),
            PairingOutcome::Throttled => panic!("the attempt was throttled"),
            PairingOutcome::AwaitingOwner => panic!("the pairing waits for the owner"),
            PairingOutcome::Declined => panic!("the owner declined the pairing"),
        }
    }

    /// Two states over two data dirs, the in-process model of the dev gateway
    /// and the packaged app running side by side.
    fn two_gateways() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        GatewayState,
        GatewayState,
    ) {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let a = GatewayState::for_tests_with_static_dir(Some(dir_a.path().to_path_buf()));
        let b = GatewayState::for_tests_with_static_dir(Some(dir_b.path().to_path_buf()));
        assert_ne!(a.log_path_for_test(), b.log_path_for_test());
        (dir_a, dir_b, a, b)
    }

    /// A `Cookie` header carrying `credential` under `name`.
    fn cookie_header_named(name: &str, credential: &str) -> axum::http::HeaderMap {
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            axum::http::header::COOKIE,
            format!("{name}={credential}").parse().unwrap(),
        );
        h
    }

    /// What a browser paired to `state` sends back.
    fn cookie_header(state: &GatewayState, credential: &str) -> axum::http::HeaderMap {
        cookie_header_named(state.device_cookie_name(), credential)
    }

    #[test]
    fn one_gateway_s_pairing_never_touches_another_s_store() {
        // The reported bug. Both owned one machine-global file, each loaded it
        // once and rewrote it whole, so every write deleted the other's rows.
        let (_a_dir, _b_dir, a, b) = two_gateways();

        let code = a
            .mint_pairing(crate::pairing::PairingIntent::labelled("My iPhone"))
            .unwrap()
            .secret;
        let credential = paired_credential(
            a.redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
                .unwrap(),
        );
        assert_eq!(a.paired_devices().devices.len(), 1);
        assert!(b.paired_devices().devices.is_empty());
        assert!(!b.log_path_for_test().exists());

        // B pairing its own device must leave A's file exactly as it was.
        let code_b = b
            .mint_pairing(crate::pairing::PairingIntent::default())
            .unwrap()
            .secret;
        b.redeem_pairing(
            &code_b,
            crate::pairing::PairingChannel::Public,
            Some("My MacBook"),
            None,
        )
        .unwrap();
        let a_store = a.replayed_for_test().devices;
        assert_eq!(a_store.devices.len(), 1);
        assert_eq!(a_store.devices[0].label, "My iPhone");
        assert_eq!(b.replayed_for_test().devices.devices.len(), 1);

        // And the credential names its own gateway, nobody else's.
        let headers = cookie_header(&a, &credential);
        assert!(matches!(
            a.authorize(&headers, auth::CookieForm::Plain),
            auth::Authorization::Device { .. }
        ));
        assert_eq!(
            b.authorize(&headers, auth::CookieForm::Plain),
            auth::Authorization::Unauthorized
        );
    }

    #[test]
    fn a_code_minted_on_one_gateway_is_unknown_to_the_other() {
        // Pinned because it is the CHOSEN behaviour, not an accident. A device
        // pairs to a gateway, so `lucidos pair` refuses to guess which one.
        let (_a_dir, _b_dir, a, b) = two_gateways();
        let code = a
            .mint_pairing(crate::pairing::PairingIntent::default())
            .unwrap()
            .secret;
        assert!(matches!(
            b.redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
                .unwrap(),
            PairingOutcome::Rejected
        ));
        assert!(matches!(
            a.redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
                .unwrap(),
            PairingOutcome::Paired(_)
        ));
    }

    #[test]
    fn revoking_on_one_gateway_leaves_the_other_s_device_alone() {
        let (_a_dir, _b_dir, a, b) = two_gateways();
        let code_a = a
            .mint_pairing(crate::pairing::PairingIntent::default())
            .unwrap()
            .secret;
        a.redeem_pairing(
            &code_a,
            crate::pairing::PairingChannel::Public,
            Some("My iPhone"),
            None,
        )
        .unwrap();
        let code_b = b
            .mint_pairing(crate::pairing::PairingIntent::default())
            .unwrap()
            .secret;
        let cred_b = paired_credential(
            b.redeem_pairing(
                &code_b,
                crate::pairing::PairingChannel::Public,
                Some("My iPhone"),
                None,
            )
            .unwrap(),
        );

        let id_a = a.paired_devices().devices[0].id.clone();
        assert!(a.revoke_device(&id_a).unwrap());

        assert!(a.paired_devices().devices.is_empty());
        assert_eq!(b.paired_devices().devices.len(), 1);
        assert!(matches!(
            b.authorize(&cookie_header(&b, &cred_b), auth::CookieForm::Plain),
            auth::Authorization::Device { .. }
        ));
    }

    // ── The event log is the only truth about devices ───────────────────────

    #[test]
    fn a_late_seen_stamp_cannot_bring_a_revoked_device_back() {
        // A last-seen append is spawned, a revoke lands first, and the stamp
        // then reaches the file after it. Replay must still find no device,
        // or the next boot would re-pair a device the user revoked.
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .seed_device_for_test(auth::PairedDevice {
                id: "device-1".into(),
                label: "My iPhone".into(),
                credential_digest: auth::digest("cred-abc"),
                paired_at: "2020-01-01T00:00:00Z".into(),
                last_seen_at: None,
            })
            .unwrap();
        assert_eq!(state.replayed_for_test().devices.devices.len(), 1);

        state.revoke_device("device-1").unwrap();
        state
            .inner
            .event_log
            .lock()
            .unwrap()
            .append(&[LoggedEvent::now(GatewayEvent::DeviceSeen {
                device_id: "device-1".into(),
            })])
            .unwrap();
        assert!(
            state.replayed_for_test().devices.devices.is_empty(),
            "a revoked device must not come back through a later stamp"
        );
    }

    #[tokio::test]
    async fn revoking_a_device_ends_its_live_connections() {
        use futures::FutureExt as _;
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .seed_device_for_test(auth::PairedDevice {
                id: "device-1".into(),
                label: "My iPhone".into(),
                credential_digest: auth::digest("cred-abc"),
                paired_at: "2020-01-01T00:00:00Z".into(),
                last_seen_at: None,
            })
            .unwrap();
        assert!(state.device_is_paired("device-1"));
        let access = Access::Device("device-1".into());
        let mut registration = state
            .live_connections()
            .register(vec![access.clone()], || state.access_is_held(&access));
        assert!(
            registration.ended().now_or_never().is_none(),
            "a paired device keeps its connection"
        );

        state.revoke_device("device-1").unwrap();
        assert!(
            registration.ended().now_or_never().is_some(),
            "the connection ends"
        );
        assert!(!state.device_is_paired("device-1"));
    }

    #[test]
    fn every_pairing_and_revoke_replays_to_the_live_state() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        for label in ["My iPhone", "My MacBook"] {
            let code = state
                .mint_pairing(crate::pairing::PairingIntent::default())
                .unwrap()
                .secret;
            state
                .redeem_pairing(
                    &code,
                    crate::pairing::PairingChannel::Public,
                    Some(label),
                    None,
                )
                .unwrap();
        }
        let first = state.paired_devices().devices[0].id.clone();
        state.revoke_device(&first).unwrap();
        assert_eq!(state.replayed_for_test(), state.directory());
        assert_eq!(state.directory().users.len(), 1);
    }

    // ── The engines this gateway spawns stay off the network ─────────────────

    #[test]
    fn every_spawn_forgets_the_engine_contract_its_route_kept() {
        let state = GatewayState::for_tests();
        let contracts = || state.inner.engine_contracts.read().unwrap().len();
        let contract = lucidos_gateway_stamp::workspace_client::ClientContract::engine();
        state
            .inner
            .engine_contracts
            .write()
            .unwrap()
            .insert("dev".into(), contract);
        let ws = Workspace::gateway_provisioned("dev".into(), "Dev".into(), 51996);
        let provisioned = postgres::Provisioned {
            database_url: "postgres:///fixture".into(),
            handle: postgres::PgHandle::External,
        };
        let dir = tempfile::tempdir().unwrap();
        let _ = state.spawn_engine_for(&ws, dir.path(), &provisioned);
        assert_eq!(contracts(), 0, "a respawn keeps the route");
    }

    // ── Reaping a stopped engine ─────────────────────────────────────────────
    //
    // A teardown that SIGNALS without WAITING leaves a `<defunct>` engine behind
    // for the gateway's whole lifetime. Both arms of `stop_engine_process` are
    // exercised against a real fork: a zombie is a property of the process
    // table, and no test that stubs the process layer can produce one.

    /// A throwaway workspace dir, removed when its guard drops.
    #[cfg(unix)]
    fn reap_scratch_dir() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(dir.join(".lucidos")).unwrap();
        (tmp, dir)
    }

    /// Block until `pid` has left the process table ENTIRELY, rather than
    /// merely exited. `ps` prints a state for a zombie and nothing at all for a
    /// reaped pid, which is the distinction under test. Never calls `waitpid`
    /// itself, which would perform the reap it is checking for.
    ///
    /// An unspawnable `ps` PANICS rather than reading as gone. Empty means the
    /// pid is absent, so defaulting to it on an `Err` would make a broken probe
    /// report a clean process table. The sibling `wait_until_defunct` in
    /// `stack.rs` can default, because there empty means "not defunct yet",
    /// which fails safe.
    #[cfg(unix)]
    fn wait_until_reaped(pid: u32) -> bool {
        for _ in 0..400 {
            let out = std::process::Command::new("ps")
                .args(["-o", "state=", "-p", &pid.to_string()])
                .output()
                .expect("ps must run: without it this helper cannot observe the process table");
            let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if state.is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A minimal stack pointed at `dir`. Only `engine` and `resolved_dir` matter
    /// to `stop_engine_process`; the rest is filler.
    #[cfg(unix)]
    fn reap_test_stack(engine: Option<std::process::Child>, dir: PathBuf) -> StackRuntime {
        StackRuntime {
            ws: Workspace {
                id: "reap-test".into(),
                name: "Reap Test".into(),
                dir: dir.to_string_lossy().into_owned(),
                port: 5199,
                database_url: None,
                cleanup: Default::default(),
                autostart: false,
            },
            resolved_dir: dir,
            pg: PgHandle::External,
            engine,
            keeper: EngineKeeper::Gateway,
            health: Health::Booting,
            restart_attempts: 0,
            health_misses: 0,
            last_spawn: None,
            last_error: None,
            last_unread: None,
            last_successful_backup: None,
            row_subscription: Default::default(),
        }
    }

    /// A stand-in engine: our own child, killed by the same SIGUSR1 the real one
    /// stops on (the default disposition terminates it).
    #[cfg(unix)]
    fn spawn_stand_in_engine() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep")
    }

    /// Copy the fixture under the name pidfile reclamation checks.
    /// Both platforms resolve symlinks to the target executable's name.
    #[cfg(unix)]
    fn spawn_stand_in_engine_binary(dir: &Path) -> std::process::Child {
        spawn_reclaim_fixture(dir, "stand_in_engine_body")
    }

    #[cfg(unix)]
    fn spawn_reclaim_fixture(dir: &Path, test: &str) -> std::process::Child {
        // This test binary, not `/bin/sleep`: macOS SIGKILLs a copied Apple
        // platform binary at exec, so that stand-in died on its own.
        let engine = dir.join("lucidos-engine");
        std::fs::copy(std::env::current_exe().expect("test binary"), &engine)
            .expect("copy the test binary under the engine's name");
        // Linux refuses to exec a file another thread's fork still holds open
        // for writing, which a parallel test run can briefly cause.
        for _ in 0..50 {
            match std::process::Command::new(&engine)
                .args(["--ignored", "--exact", &format!("server::tests::{test}")])
                .current_dir(dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                spawned => return spawned.expect("spawn the stand-in engine"),
            }
        }
        panic!("the stand-in engine stayed busy");
    }

    /// What a stand-in engine runs: a long sleep.
    #[test]
    #[ignore = "spawned by the reclaim tests as a stand-in engine"]
    fn stand_in_engine_body() {
        std::thread::sleep(Duration::from_secs(60));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "spawned by the bounded stop tests"]
    async fn bounded_stop_fixture() {
        let mut stop =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1()).unwrap();
        std::fs::write("ready", "").unwrap();
        stop.recv().await;
        if Path::new("drain").exists() {
            std::fs::write("drained", "").unwrap();
        } else {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }

    /// Block until the fixture has installed its signal handler, or panic once
    /// it has exited without doing so. Liveness bounds the wait, not the clock.
    /// macOS verifies each fresh copy of the binary at exec. A loaded host can
    /// stretch that past any fixed deadline, and every fixture fault ends in exit.
    #[cfg(unix)]
    fn wait_until_fixture_ready(child: &mut std::process::Child, dir: &Path) {
        while !dir.join("ready").exists() {
            if let Some(status) = child.try_wait().expect("poll the engine fixture") {
                panic!("engine fixture exited ({status}) before installing its signal handler");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn both_stop_paths_allow_graceful_exit_and_escalate_if_the_engine_stalls() {
        for (owned, drains) in [(true, true), (true, false), (false, true), (false, false)] {
            let (_tmp, dir) = reap_scratch_dir();
            if drains {
                std::fs::write(dir.join("drain"), "").unwrap();
            }
            let mut child = spawn_reclaim_fixture(&dir, "bounded_stop_fixture");
            let pid = child.id();
            wait_until_fixture_ready(&mut child, &dir);

            let grace = if drains {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(200)
            };
            let started = Instant::now();
            let reaped = if owned {
                stack::stop_child(child, grace);
                wait_until_reaped(pid)
            } else {
                stack::stop_pidfile_engine(pid, grace);
                let reaped = wait_until_reaped(pid);
                if !reaped {
                    let _ = child.kill();
                }
                let _ = child.wait();
                reaped
            };

            assert!(reaped, "engine {pid} survived (owned={owned})");
            assert_eq!(dir.join("drained").exists(), drains, "owned={owned}");
            if !drains {
                assert!(started.elapsed() >= grace);
            }
        }
    }

    /// Stand in for an engine that owns `dir`: hold its owner lock and publish
    /// `pid` the way the engine publishes its own. Drop the guard to "exit".
    fn own_as_engine(dir: &Path, pid: u32) -> lucidos_owner_lock::OwnerLock {
        let lock =
            lucidos_owner_lock::OwnerLock::acquire(&lucidos_owner_lock::engine::lock_path(dir))
                .expect("the scratch workspace's engine lock is free");
        std::fs::write(lucidos_owner_lock::engine::pid_path(dir), pid.to_string()).unwrap();
        lock
    }

    /// We hold the `Child`, so the wait rides it.
    #[cfg(unix)]
    #[test]
    fn stopping_an_engine_we_hold_the_handle_for_reaps_it() {
        let (_tmp, dir) = reap_scratch_dir();
        let child = spawn_stand_in_engine();
        let pid = child.id();
        let mut s = reap_test_stack(Some(child), dir.clone());

        stop_engine_process(&mut s);

        assert!(
            wait_until_reaped(pid),
            "an engine stopped through its Child handle is still in the process \
             table (pid {pid})"
        );
    }

    /// `reload_gateway` re-execs the gateway image in place. The pid is
    /// unchanged and the engine is STILL our child, while the `Child` handle
    /// died with the old image. The fresh image re-adopts it with
    /// `engine: None` and only the pidfile.
    #[cfg(unix)]
    #[test]
    fn stopping_a_re_adopted_engine_reaps_it_too() {
        let (_tmp, dir) = reap_scratch_dir();
        let child = spawn_stand_in_engine_binary(&dir);
        let pid = child.id();
        let _owner = own_as_engine(&dir, pid);
        // Exactly what `execv` does to the handle: dropped without a wait,
        // while the process carries on as our child.
        drop(child);

        let mut s = reap_test_stack(None, dir.clone());
        stop_engine_process(&mut s);

        assert!(
            wait_until_reaped(pid),
            "a re-adopted engine was signalled but never waited on, so pid {pid} \
             is now a zombie for the gateway's lifetime"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reclaiming_a_workspace_stops_and_reaps_its_waiting_successor() {
        let (_tmp, dir) = reap_scratch_dir();
        let successor_dir = tempfile::tempdir().unwrap();
        let mut primary = spawn_stand_in_engine_binary(&dir);
        let mut successor = spawn_stand_in_engine_binary(successor_dir.path());
        let primary_pid = primary.id();
        let successor_pid = successor.id();
        let _owner = own_as_engine(&dir, primary_pid);
        let _waiting = lucidos_owner_lock::OwnerLock::acquire(
            &lucidos_owner_lock::engine::successor_lock_path(&dir),
        )
        .unwrap();
        std::fs::write(
            lucidos_owner_lock::engine::successor_pid_path(&dir),
            successor_pid.to_string(),
        )
        .unwrap();
        stack::reclaim_stale_engine(&dir);

        let primary_reaped = wait_until_reaped(primary_pid);
        let successor_reaped = wait_until_reaped(successor_pid);
        if !primary_reaped {
            let _ = primary.kill();
        }
        if !successor_reaped {
            let _ = successor.kill();
        }
        let _ = primary.wait();
        let _ = successor.wait();
        assert!(primary_reaped, "the primary engine must be reaped");
        assert!(successor_reaped, "the waiting successor must be reaped");
    }

    /// A stale pidfile must not block the caller. The fixture is a child we
    /// have already reaped, leaving a PID that no longer names our engine.
    #[cfg(unix)]
    #[test]
    fn reclaiming_a_pid_that_is_not_our_child_returns_promptly() {
        let (_tmp, dir) = reap_scratch_dir();
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawn true");
        let pid = child.id();
        child.wait().expect("reap the fixture");
        let _owner = own_as_engine(&dir, pid);

        let started = Instant::now();
        stack::reclaim_stale_engine(&dir);

        // Comfortably below "it blocked on a wait that will never return".
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "reclaiming a pid that is not our child must not block: took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn managed_create_uses_a_new_directory_outside_gateway_data() {
        let root = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
        let workspaces = root.path().join(lucidos_home::WORKSPACES_DIR_NAME);
        let occupied = workspaces.join("myws");
        std::fs::create_dir_all(&occupied).unwrap();
        let note = occupied.join("keep-me");
        std::fs::write(&note, "belongs to another gateway").unwrap();

        let _publication = state.resource_publication_lock().unwrap();
        let created = state.reserve_new_workspace("Myws", None, |ws| ws).unwrap();
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(saved.get("myws"), Some(&created));
        let dir = created.resolve_dir(state.app_data());
        assert_eq!(dir, workspaces.canonicalize().unwrap().join("myws-2"));
        assert!(dir.is_dir());
        assert_eq!(
            std::fs::read_to_string(note).unwrap(),
            "belongs to another gateway"
        );
    }

    #[test]
    fn managed_create_rolls_back_a_registry_write_failure() {
        let root = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
        std::fs::create_dir_all(&state.inner.storage.registry_path).unwrap();
        let workspaces = root.path().join(lucidos_home::WORKSPACES_DIR_NAME);
        let occupied = workspaces.join("myws");
        std::fs::create_dir_all(&occupied).unwrap();
        let _publication = state.resource_publication_lock().unwrap();

        assert!(state.reserve_new_workspace("Myws", None, |ws| ws).is_err());
        assert!(!state.inner.registry.lock().unwrap().contains("myws"));
        assert!(occupied.is_dir());
        assert!(!workspaces.join("myws-2").exists());
    }

    #[tokio::test]
    async fn managed_archive_restore_reserves_a_fresh_directory_before_provisioning_postgres() {
        let root = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
        let workspaces = root.path().join(lucidos_home::WORKSPACES_DIR_NAME);
        let occupied = workspaces.join("myws");
        std::fs::create_dir_all(&occupied).unwrap();
        let note = occupied.join("keep-me");
        std::fs::write(&note, "keep me").unwrap();
        let ws = Workspace::gateway_provisioned("myws".into(), "myws".into(), 5000);
        let archive = root.path().join("archive.enc");

        let _postgres = state.inner.storage.pg_lock.lock().await;
        let mut restore = std::pin::pin!(state.run_restore(ws, &archive, "unused"));
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(restore.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        assert!(workspaces.join("myws-2/data").is_dir());
        assert!(
            lucidos_gateway_storage::workspace_storage::require_no_pending_archive_restore(
                state.app_data()
            )
            .is_err()
        );
        assert!(!state
            .app_data()
            .join(lucidos_home::WORKSPACES_DIR_NAME)
            .exists());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep me");
    }

    /// Another account can read a program's launch arguments, and on macOS a
    /// program of the same account can read its launch environment.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restore_hands_over_the_key_on_standard_input_and_the_database_provenance() {
        use std::os::unix::fs::PermissionsExt;
        for managed in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
            let engine = state.engine_bin().to_path_buf();
            let seen = root.path().join("seen");
            std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
            let script = format!(
                "#!/bin/sh\nread -r key\nprintf 'key=%s\\n' \"$key\" > '{0}.key'\n{{ echo \"$*\"; env; }} > '{0}'\necho LUCIDOS_RESTORE_WARNING=noted\n",
                seen.display()
            );
            std::fs::write(&engine, script).unwrap();
            std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).unwrap();

            let warnings = state
                .run_restore_cli(
                    root.path(),
                    RestoreDatabase {
                        url: "postgres:///fixture",
                        provenance: stack::DatabaseProvenance {
                            managed,
                            container: (!managed).then_some("pg"),
                        },
                    },
                    &root.path().join("archive.enc"),
                    "the-restore-key",
                )
                .await
                .unwrap();

            assert_eq!(warnings, ["noted"]);
            let key = std::fs::read_to_string(root.path().join("seen.key")).unwrap();
            assert_eq!(key, "key=the-restore-key\n");
            let launch = std::fs::read_to_string(&seen).unwrap();
            assert!(!launch.contains("the-restore-key"), "{launch}");
            assert!(launch.contains("DATABASE_URL=postgres:///fixture"));
            assert_eq!(
                launch.contains("LUCIDOS_MANAGED_DATABASE=1"),
                managed,
                "{launch}"
            );
            assert_eq!(
                launch.contains("LUCIDOS_DATABASE_CONTAINER=pg"),
                !managed,
                "{launch}"
            );
        }
    }

    /// The lock check and the `kill` are two steps, and the OS reuses pids. A
    /// pid read under a held lock must still run the engine binary before it
    /// is signalled, because SIGUSR1's default disposition terminates.
    #[cfg(unix)]
    #[test]
    fn reclaiming_a_pid_reused_by_another_program_leaves_it_running() {
        let (_tmp, dir) = reap_scratch_dir();
        let mut bystander = spawn_stand_in_engine();
        let _owner = own_as_engine(&dir, bystander.id());

        stack::reclaim_stale_engine(&dir);

        // Long enough for a delivered SIGUSR1 to have terminated it.
        std::thread::sleep(Duration::from_millis(200));
        let survived = matches!(bystander.try_wait(), Ok(None));
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(
            survived,
            "a pidfile reclaim killed a process that is not the engine"
        );
    }

    /// Two gateways on one data directory: the second learns it lost, and the
    /// pidfile keeps naming the first.
    #[test]
    fn a_second_gateway_cannot_claim_an_owned_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let first = claim_data_dir(dir.path(), None)
            .unwrap()
            .expect("a free data dir");
        let pid_path = lucidos_owner_lock::gateway::pid_path(dir.path());
        assert_eq!(
            std::fs::read_to_string(&pid_path).unwrap(),
            std::process::id().to_string()
        );
        std::fs::write(&pid_path, "the-winner").unwrap();
        assert!(claim_data_dir(dir.path(), None).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(&pid_path).unwrap(),
            "the-winner",
            "a loser must not name itself"
        );
        drop(first);
    }

    /// A claim reads the inherited descriptor from its caller, never from the
    /// process env. A test binary inherits that env from whatever launched it.
    #[test]
    fn a_claim_never_reads_the_process_env() {
        let source = include_str!("server.rs");
        for function in ["fn claim_data_dir(", "fn inherited_lock("] {
            let start = source.find(function).expect("the function exists");
            let body = &source[start..start + source[start..].find("\n}\n").expect("it ends")];
            assert!(!body.contains("env::"), "{body}");
        }
    }

    /// A data dir from before the storage-root rule converges on the claim.
    #[cfg(unix)]
    #[test]
    fn claiming_the_data_dir_makes_it_a_storage_root() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let _lock = claim_data_dir(dir.path(), None)
            .unwrap()
            .expect("a free data dir");
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, lucidos_home::STORAGE_ROOT_MODE);
    }

    /// The Lucidos home is a storage root before the gateway reads anything.
    #[test]
    fn the_gateway_asserts_the_lucidos_home_first() {
        let source = include_str!("server.rs");
        let run = &source[source.find("pub async fn run(").expect("run() exists")..];
        let asserted = run
            .find("lucidos_home::ensure()?")
            .expect("run() asserts the Lucidos home");
        let claimed = run
            .find("claim_data_dir(&app_data,")
            .expect("run() claims the data dir");
        assert!(asserted < claimed);
    }

    /// A reload re-exec keeps its lock. The inherited descriptor shares the
    /// open file that holds it, so the new image takes it again. Every other
    /// opener, rival gateway or not, is still refused.
    #[cfg(unix)]
    #[test]
    fn a_reloaded_gateway_takes_back_the_lock_it_carried_across_exec() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().unwrap();
        let lock_path = lucidos_owner_lock::gateway::lock_path(dir.path());
        let before_exec = lucidos_owner_lock::OwnerLock::acquire(&lock_path).unwrap();
        // SAFETY: dup of a descriptor this test owns, as exec would carry it.
        let carried = unsafe { libc::dup(before_exec.as_raw_fd()) };

        let after_exec = inherited_lock(&lock_path, Some(&carried.to_string()))
            .unwrap()
            .expect("the carried descriptor still holds the lock");
        assert!(lucidos_owner_lock::OwnerLock::try_acquire(&lock_path)
            .unwrap()
            .is_none());
        drop(after_exec);
        drop(before_exec);
    }

    /// A stale variable naming some other open file is not a lock, and the
    /// descriptor is left open for whoever owns it.
    #[cfg(unix)]
    #[test]
    fn an_inherited_descriptor_naming_another_file_is_ignored() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().unwrap();
        let other = std::fs::File::create(dir.path().join("other")).unwrap();
        let lock_path = lucidos_owner_lock::gateway::lock_path(dir.path());
        std::fs::write(&lock_path, "").unwrap();
        let fd = other.as_raw_fd().to_string();
        assert!(inherited_lock(&lock_path, Some(&fd)).unwrap().is_none());
        assert!(inherited_lock(&lock_path, Some("not-a-fd"))
            .unwrap()
            .is_none());
        // SAFETY: F_GETFD only asks whether the descriptor is still open.
        assert!(unsafe { libc::fcntl(other.as_raw_fd(), libc::F_GETFD) } >= 0);
    }

    /// A loser must touch nothing: no registry, no token, no engine. Pinned on
    /// the source, because the property is an ordering inside `run`.
    #[test]
    fn the_gateway_claims_its_data_dir_before_anything_else() {
        let source = include_str!("server.rs");
        let run = &source[source.find("pub async fn run(").expect("run() exists")..];
        let claimed = run
            .find("claim_data_dir(&app_data,")
            .expect("run() claims the data dir");
        for later in [
            "validate_engine_bin(",
            "Registry::load(",
            "ensure_local_token()",
            ".boot_registered_workspaces(",
            "serve(state",
        ] {
            let at = run.find(later).unwrap_or_else(|| panic!("{later} moved"));
            assert!(claimed < at, "{later} runs before the data dir is owned");
        }
    }

    /// A client captures the loopback CA when it is built, and an engine's
    /// preview leaf is signed by it. So on the boot that creates the CA, it
    /// must exist before either. Pinned on the source, like the test above.
    #[test]
    fn the_gateway_creates_the_loopback_ca_before_any_client_or_engine() {
        let source = include_str!("server.rs");
        let run = &source[source.find("pub async fn run(").expect("run() exists")..];
        let created = run
            .find("spawn_blocking(loopback_tls)")
            .expect("run() creates the loopback CA");
        for later in [
            "PeerConnection::new()",
            ".boot_registered_workspaces(",
            "handover_after_reload(",
        ] {
            let at = run.find(later).unwrap_or_else(|| panic!("{later} moved"));
            assert!(created < at, "{later} runs before the loopback CA exists");
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn restarts(ids: &[&str]) -> Vec<(String, Handover)> {
        ids.iter()
            .map(|id| (id.to_string(), Handover::Restart))
            .collect()
    }

    /// A switch hands its workspaces to the re-exec, and the new image reads them.
    #[test]
    fn a_reload_hands_its_workspaces_to_the_new_image() {
        let handover = vec![
            ("dev".to_string(), Handover::Restart),
            ("myws".to_string(), Handover::Start),
            ("eval".to_string(), Handover::Respawn),
        ];
        let args = reload_args(strings(&["--flag"]), &handover);
        assert_eq!(args[0], "--flag");
        assert_eq!(handover_after_reload(args), handover);
    }

    /// A restart also covers a stack that came up after the start was asked for.
    #[test]
    fn a_restart_wins_over_a_start_of_the_same_workspace() {
        for kinds in [
            [Handover::Start, Handover::Restart],
            [Handover::Restart, Handover::Start],
        ] {
            let mut scheduled = ReloadRequest::default();
            scheduled.merge(kinds.map(|k| ("dev".to_string(), k)));
            assert_eq!(scheduled.handover.get("dev"), Some(&Handover::Restart));
        }
    }

    fn register_stopped(state: &GatewayState, dir: &Path, id: &str) {
        state.register_for_test(Workspace {
            id: id.into(),
            name: id.into(),
            dir: dir.join(id).to_string_lossy().into_owned(),
            port: 5199,
            database_url: None,
            cleanup: Default::default(),
            autostart: false,
        });
    }

    /// The bug: a start skipped the move, so the old gateway spawned the
    /// engine. When the gateway moves first, the new image must start it.
    #[tokio::test]
    async fn a_start_hands_its_workspace_to_the_new_image_when_the_gateway_moves_first() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        register_stopped(&state, dir.path(), "dev");
        // A reload is already scheduled, so this one joins it rather than exec.
        *state.inner.scheduled_reload.lock().unwrap() = Some(ReloadRequest::default());

        state.start_stopped("dev", true).await;

        let handover = state
            .inner
            .scheduled_reload
            .lock()
            .unwrap()
            .as_ref()
            .map(|request| request.handover.clone());
        assert_eq!(
            handover,
            Some([("dev".to_string(), Handover::Start)].into_iter().collect())
        );
        assert!(state.running_engine_addresses().await.is_empty());
    }

    /// A page load in the reload delay must not start the workspace here.
    /// The new image would adopt that engine and its start would do nothing.
    #[tokio::test]
    async fn the_old_image_starts_nothing_it_hands_over() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        register_stopped(&state, dir.path(), "dev");
        *state.inner.scheduled_reload.lock().unwrap() = Some(ReloadRequest {
            handover: [("dev".to_string(), Handover::Start)].into_iter().collect(),
            ..ReloadRequest::default()
        });

        state.lazy_start("dev").await;

        assert!(state.inner.stacks.lock().await.is_empty());
    }

    /// A Stop before the new image claims the start cancels it.
    #[tokio::test]
    async fn a_stop_before_the_handed_over_start_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        register_stopped(&state, dir.path(), "dev");
        state.inner.handed_over.lock().unwrap().insert("dev".into());

        state.stop_workspace("dev", None).await.unwrap();
        state.start_handed_over("dev").await;

        assert!(state.inner.handed_over.lock().unwrap().is_empty());
        assert!(state.running_engine_addresses().await.is_empty());
    }

    /// A failed re-exec starts on this image instead. A Stop that lands
    /// after the exec failed must still cancel that start.
    #[tokio::test]
    async fn a_stop_after_a_failed_exec_cancels_the_fallback_start() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        register_stopped(&state, dir.path(), "dev");
        let handover = vec![
            ("dev".to_string(), Handover::Start),
            ("eval".to_string(), Handover::Restart),
        ];

        state.keep_fallbacks_handed_over(&handover);
        let waiting = state.inner.handed_over.lock().unwrap().clone();
        assert_eq!(waiting, ["dev".to_string()].into_iter().collect());
        state.stop_workspace("dev", None).await.unwrap();
        state.finish_on_this_image(handover).await;

        assert!(state.inner.handed_over.lock().unwrap().is_empty());
        assert!(state.running_engine_addresses().await.is_empty());
    }

    /// A later reload, such as the picker's, must not restart them again.
    #[tokio::test]
    async fn a_stop_takes_its_workspace_out_of_a_scheduled_hand_over() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        for id in ["dev", "eval"] {
            state.register_for_test(Workspace {
                id: id.into(),
                name: id.into(),
                dir: dir.path().join(id).to_string_lossy().into_owned(),
                port: 5199,
                database_url: None,
                cleanup: Default::default(),
                autostart: false,
            });
        }
        for stopped in [Handover::Restart, Handover::Start] {
            *state.inner.scheduled_reload.lock().unwrap() = Some(ReloadRequest {
                handover: [
                    ("dev".to_string(), Handover::Restart),
                    ("eval".to_string(), stopped),
                ]
                .into_iter()
                .collect(),
                ..ReloadRequest::default()
            });

            state.stop_workspace("eval", None).await.unwrap();

            let handover = state
                .inner
                .scheduled_reload
                .lock()
                .unwrap()
                .as_ref()
                .map(|request| request.handover.clone());
            assert_eq!(handover, Some(restarts(&["dev"]).into_iter().collect()));
        }
    }

    /// The new image has no stack for a workspace it has not adopted yet. A
    /// Stop then must still cancel the restart and keep the engine unadopted.
    #[tokio::test]
    async fn a_stop_before_adoption_cancels_the_handed_over_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state.register_for_test(Workspace {
            id: "eval".into(),
            name: "eval".into(),
            dir: dir.path().join("eval").to_string_lossy().into_owned(),
            port: 5199,
            database_url: None,
            cleanup: Default::default(),
            autostart: false,
        });
        state
            .inner
            .handed_over
            .lock()
            .unwrap()
            .insert("eval".into());

        state.stop_workspace("eval", None).await.unwrap();

        assert!(state.inner.handed_over.lock().unwrap().is_empty());
        assert!(state.stop_record("eval").is_some());
        state.restart_handed_over("eval").await;
        assert!(state.running_engine_addresses().await.is_empty());
    }

    #[test]
    fn a_later_reload_drops_the_earlier_hand_over() {
        let handed = reload_args(
            strings(&["--flag"]),
            &[
                ("dev".to_string(), Handover::Restart),
                ("eval".to_string(), Handover::Start),
            ],
        );
        assert_eq!(reload_args(handed.clone(), &[]), strings(&["--flag"]));
        let again = reload_args(handed, &restarts(&["myws"]));
        assert_eq!(handover_after_reload(again.clone()), restarts(&["myws"]));
        assert_eq!(again.len(), 2);
    }

    #[test]
    fn an_image_started_without_a_hand_over_restarts_nothing() {
        assert!(handover_after_reload(strings(&["--flag"])).is_empty());
        assert!(handover_after_reload(reload_args(strings(&[]), &restarts(&[""]))).is_empty());
    }

    /// The engine must hold the clicking device before anything can signal it,
    /// or the switch settles as a crash. Pinned on the source, because the
    /// property is an ordering inside `restart_running`.
    #[test]
    fn a_restart_posts_the_intent_before_the_gateway_moves_first() {
        let source = include_str!("server.rs");
        let (_, restart) = source
            .split_once("pub async fn restart_running<")
            .expect("restart_running exists");
        let (restart, _) = restart
            .split_once("pub(crate) fn note_restart_accepted(")
            .expect("restart_running ends before restart acceptance");
        let notified = restart
            .find("self.notify_restart_intent(&s, requested_by).await")
            .expect("restart_running posts the intent");
        let reloaded = restart
            .find("self.reload_gateway_for(|scheduled|")
            .expect("restart_running can move the gateway first");
        let respawned = restart
            .find("self.respawn_requested(&mut s, &operation)")
            .expect("restart_running respawns");
        assert!(notified < reloaded && notified < respawned);
    }

    #[test]
    fn a_respawn_starts_before_boot_adoption_and_legacy_restart_waits() {
        let source = include_str!("server.rs");
        let (_, boot) = source
            .split_once("async fn boot_registered_workspaces(")
            .unwrap();
        let (boot, _) = boot
            .split_once("async fn adopt_or_start_registered(")
            .unwrap();
        let archive = boot.find(".recover_archive_storage()").unwrap();
        let relocated = boot.find(".relocate_legacy_workspaces()").unwrap();
        let recovered = boot.find(".recover_snapshot_restores()").unwrap();
        let early = boot.find(".launch_reload_respawns(").unwrap();
        let adopted = boot.find(".adopt_or_start_registered(&skip_boot)").unwrap();
        assert!(archive < relocated && relocated < recovered);
        assert!(recovered < early && early < adopted);

        let (_, run) = source.split_once("pub async fn run(").unwrap();
        let booted = run.find(".boot_registered_workspaces(").unwrap();
        let legacy = run.find("restarter.restart_handed_over(").unwrap();
        assert!(booted < legacy);
    }

    #[test]
    fn a_reload_keeps_the_drain_when_stop_cancels_the_respawn() {
        let mut reload = ReloadRequest::default();
        reload.respawn("dev", stack::EngineDrain::default());
        reload.cancel("dev");
        assert!(reload.handover.is_empty());
        assert!(reload.drains.contains_key("dev"));
        reload.merge([("dev".into(), Handover::Start)]);
        assert_eq!(reload.handover["dev"], Handover::Respawn);
    }

    #[tokio::test]
    async fn a_reload_keeps_restart_timing_until_spawn_or_stop() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        register_stopped(&state, dir.path(), "dev");
        state.inner.handed_over.lock().unwrap().insert("dev".into());
        state.inner.restart_spans.lock().unwrap().insert(
            "dev".into(),
            GatewayRestartSpan {
                requested_at_ms: 42,
                ..GatewayRestartSpan::default()
            },
        );
        state.launch_reload_respawns(
            &[("dev".into(), Handover::Respawn)],
            BTreeMap::from([("dev".into(), stack::EngineDrain::default())]),
            &HashSet::new(),
        );

        assert!(state.stop_record("dev").is_some());
        assert_eq!(
            state.inner.restart_spans.lock().unwrap()["dev"].requested_at_ms,
            42
        );

        state.stop_workspace("dev", None).await.unwrap();

        assert!(!state
            .inner
            .restart_spans
            .lock()
            .unwrap()
            .contains_key("dev"));
    }

    #[test]
    fn reload_validation_precedes_drain_preparation() {
        let state = GatewayState::for_tests();
        assert!(state
            .reload_gateway_for(|_| panic!("drain requested"))
            .is_err());
    }

    #[test]
    fn reload_seeds_the_binary_cache_only_for_the_image_it_observed() {
        let exe = tempfile::NamedTempFile::new().unwrap();
        let mtime = gateway_binary_mtime(exe.path()).unwrap();
        for (build_id, observed_mtime, expected) in [
            (GATEWAY_BUILD_ID, mtime, Some(mtime)),
            ("different-build", mtime, None),
            (GATEWAY_BUILD_ID, std::time::UNIX_EPOCH, None),
        ] {
            let cache = GatewayBinaryCheck::after_exec(
                Some(ObservedGatewayBinary {
                    mtime: observed_mtime,
                    build_id: build_id.to_string(),
                }),
                Some(exe.path()),
            );
            assert_eq!(cache.last_mtime, expected);
            assert!(!cache.update_available);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_reload_keeps_ownership_of_the_draining_stack() {
        let (_tmp, dir) = reap_scratch_dir();
        let mut draining = spawn_stand_in_engine_binary(&dir);
        let _owner =
            lucidos_owner_lock::OwnerLock::acquire(&lucidos_owner_lock::engine::lock_path(&dir))
                .unwrap();
        std::fs::write(
            lucidos_owner_lock::engine::pid_path(&dir),
            draining.id().to_string(),
        )
        .unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.clone()));
        let runtime = reap_test_stack(None, dir);
        let id = runtime.ws.id.clone();
        let runtime = Arc::new(AsyncMutex::new(runtime));
        state
            .inner
            .stacks
            .lock()
            .await
            .insert(id.clone(), runtime.clone());
        let handover = vec![(id.clone(), Handover::Respawn)];
        state.keep_fallbacks_handed_over(&handover);
        let _provision = state.inner.storage.pg_lock.lock().await;
        let mut fallback = std::pin::pin!(state.finish_on_this_image(handover));

        assert!(futures::poll!(&mut fallback).is_pending());
        assert!(state.boot_elapsed(&id).is_some());
        let second_reload = state.reload_gateway(None);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let still_draining = draining.try_wait().unwrap().is_none();
        let _ = draining.kill();
        let _ = draining.wait();
        assert!(still_draining);
        assert_eq!(
            second_reload.unwrap_err().to_string(),
            "a previous engine handover is still in progress"
        );
    }

    /// Rust writes both pidfiles and the shell launchers read them, so the
    /// shell's paths must name the same files. Shell cannot import the paths.
    #[test]
    fn the_shell_reads_the_pidfiles_the_owners_write() {
        use lucidos_owner_lock::{build_watch, engine, gateway};
        let workspace_sh = include_str!("../../../scripts/lib/workspace.sh");
        let flock_sh = include_str!("../../../scripts/lib/flock.sh");
        let name = |p: std::path::PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
        let rel = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
        let gateway_pid = name(gateway::pid_path(Path::new("/d")));
        assert!(
            workspace_sh.contains(&format!(
                "gateway_pidfile()  {{ echo \"$(gateway_data_dir)/{gateway_pid}\"; }}"
            )),
            "workspace.sh's gateway_pidfile must name {gateway_pid}"
        );
        for (function, path) in [
            ("engine_lock_path", rel(engine::lock_path(Path::new("")))),
            ("engine_pid_path", rel(engine::pid_path(Path::new("")))),
            (
                "engine_successor_lock_path",
                rel(engine::successor_lock_path(Path::new(""))),
            ),
            (
                "engine_successor_pid_path",
                rel(engine::successor_pid_path(Path::new(""))),
            ),
        ] {
            assert!(
                flock_sh.contains(&format!("{function}() {{ echo \"$1/{path}\"; }}")),
                "flock.sh's {function} must name {path}"
            );
        }
        let dir = name(build_watch::dir(Path::new("/app")));
        assert!(
            workspace_sh.contains(&format!("echo \"$(frontend_source_dir)/{dir}\"; }}")),
            "workspace.sh's build_watch_dir must name {dir}"
        );
        let source_store_sh = include_str!("../../../scripts/lib/source_store.sh");
        for app in [
            "$store/frontend/crates/lucidos-app",
            "$checkout/crates/lucidos-app",
        ] {
            assert!(
                source_store_sh.contains(&format!("echo \"{app}\"\n")),
                "source_store.sh's frontend_source_dir must name {app}"
            );
        }
        for path in [
            build_watch::watch_lock_path(Path::new("/app")),
            build_watch::pid_path(Path::new("/app")),
            build_watch::consumers_lock_path(Path::new("/app")),
        ] {
            let file = name(path);
            assert!(
                workspace_sh.contains(&format!("echo \"$(build_watch_dir)/{file}\"; }}")),
                "workspace.sh must name the build-watch's {file}"
            );
        }
    }

    /// The supervisor stops on the already-running exit, so it must name the
    /// same number. Shell cannot import the constant, hence a pin.
    #[test]
    fn the_supervisor_treats_already_running_as_a_clean_stop() {
        let script = include_str!("../../../scripts/lib/gateway_supervisor.sh");
        assert!(
            script.contains(&format!(
                "local already_running_exit={ALREADY_RUNNING_EXIT}"
            )),
            "gateway_supervisor.sh must carry ALREADY_RUNNING_EXIT"
        );
    }

    #[test]
    fn only_the_harness_gateway_may_run_a_build_in_place() {
        let script = include_str!("../../../scripts/lib/e2e_gateway.sh");
        let folder =
            format!("e2e_gateway_dir() {{ echo \"$E2E_WORKSPACE/{E2E_GATEWAY_SUBPATH}\"; }}");
        for line in [
            folder.as_str(),
            "\"LUCIDOS_GATEWAY_DATA=$data\"",
            "$(e2e_gateway_env \"$dir\" ",
        ] {
            assert!(script.contains(line), "no {line} in e2e_gateway.sh");
        }
        assert!(is_e2e_harness_data(Path::new("/ws/.lucidos/e2e-gateway")));
        let shared = Path::new("/home/u/.lucidos/private/gateway");
        assert!(!is_e2e_harness_data(shared));
    }

    /// A pidfile with no owner lock behind it names nobody. The holder that
    /// wrote it has exited, so the pid may now be a successor still waiting for
    /// the lock. Reclaim and liveness both read through `live_engine_pid`.
    #[test]
    fn an_unlocked_pidfile_names_no_engine() {
        let (_tmp, dir) = reap_scratch_dir();
        // The lock file a lock-aware engine left behind when it exited.
        std::fs::write(lucidos_owner_lock::engine::lock_path(&dir), "").unwrap();
        std::fs::write(lucidos_owner_lock::engine::pid_path(&dir), "4242").unwrap();
        assert_eq!(stack::live_engine_pid(&dir), None);
        assert!(!stack::adopted_engine_alive(&dir));
    }

    // ── Retrying an optional bind ────────────────────────────────────────────

    #[test]
    fn the_optional_bind_backoff_doubles_and_caps() {
        let mut delay = OPTIONAL_BIND_RETRY_START;
        let mut seen = vec![delay];
        for _ in 0..12 {
            let next = next_bind_retry_delay(delay);
            assert!(
                next >= delay,
                "backoff must never shrink: {next:?} < {delay:?}"
            );
            assert!(
                next <= OPTIONAL_BIND_RETRY_MAX,
                "backoff must stay under the ceiling: {next:?}"
            );
            delay = next;
            seen.push(delay);
        }
        assert_eq!(
            delay, OPTIONAL_BIND_RETRY_MAX,
            "backoff must actually reach the ceiling, not creep toward it"
        );
        assert_eq!(seen[1], Duration::from_secs(2), "first re-attempt doubles");
    }

    #[test]
    fn the_first_optional_bind_retry_is_prompt() {
        // A tailnet interface appears seconds after login, so the schedule has to
        // start well below its ceiling or the common case waits for nothing.
        assert!(OPTIONAL_BIND_RETRY_START < OPTIONAL_BIND_RETRY_MAX);
        assert!(OPTIONAL_BIND_RETRY_START <= Duration::from_secs(1));
    }

    // ── What boot_all brings up ──────────────────────────────────────────────

    fn workspace(id: &str, autostart: bool) -> Workspace {
        Workspace {
            id: id.to_string(),
            name: id.to_string(),
            dir: format!("workspaces/{id}"),
            port: 5000,
            database_url: None,
            cleanup: Default::default(),
            autostart,
        }
    }

    // An engine adopted after a gateway restart is not this process's child.
    // Only its pidfile can name it as Lucidos for the slowness banner.
    #[test]
    fn lucidos_roots_name_spawned_and_adopted_engines() {
        let dir = tempfile::tempdir().unwrap();
        let _owner = own_as_engine(dir.path(), 4242);
        let state = GatewayState::for_tests();

        let roots = state.lucidos_roots(vec![
            RunningEngine::Child(77),
            RunningEngine::Adopted(dir.path().to_path_buf()),
        ]);
        assert_eq!(roots, [std::process::id() as i32, 77, 4242]);
    }

    #[tokio::test]
    async fn a_stopped_workspace_contributes_no_engine_root() {
        // Registered, with a pidfile left behind, but no live stack.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".lucidos")).unwrap();
        std::fs::write(dir.path().join(".lucidos/engine.pid"), "4242\n").unwrap();
        let state = GatewayState::for_tests();
        let mut ws = workspace("myws", false);
        ws.dir = dir.path().to_string_lossy().into_owned();
        state.inner.registry.lock().unwrap().workspaces.push(ws);

        assert!(state.running_engines().await.is_empty());
    }

    // A packaged Restart stops every engine, so nothing is healthy and
    // `autostart` alone would leave the workspace the user was sitting in
    // stopped. A restore must not consult the flag.
    #[test]
    fn a_workspace_the_last_teardown_stopped_comes_back_without_autostart() {
        let restore: HashSet<String> = ["myws".to_string()].into_iter().collect();
        assert_eq!(
            boot_action(&workspace("myws", false), FoundEngine::None, &restore),
            BootAction::Start
        );
    }

    #[test]
    fn an_autostart_workspace_comes_up_with_no_restore_record() {
        let empty = HashSet::new();
        assert_eq!(
            boot_action(&workspace("always", true), FoundEngine::None, &empty),
            BootAction::Start
        );
        assert_eq!(
            boot_action(
                &workspace("always", true),
                FoundEngine::AnotherStarters,
                &empty
            ),
            BootAction::Start,
            "its engine survived, and the gateway still owns keeping it up",
        );
    }

    /// An engine that outlived the gateway, for a workspace nobody asked to run,
    /// is adopted rather than taken over. Marking one as ours would give every
    /// eval arm a gateway-spawned replacement on the next restart (ADR 0101).
    #[test]
    fn a_surviving_engine_nobody_asked_for_is_adopted_not_taken_over() {
        let empty = HashSet::new();
        assert_eq!(
            boot_action(
                &workspace("adopted", false),
                FoundEngine::AnotherStarters,
                &empty
            ),
            BootAction::Adopt
        );
    }

    /// A reload hands every engine's key to the new image. An engine older than
    /// the https loopback must lose it, so the idle re-key replaces it.
    #[test]
    fn only_a_gateways_own_engine_older_than_the_https_loopback_goes_keyless() {
        assert!(keyless_until_respawned(FoundEngine::AGatewaysOwn, false));
        assert!(!keyless_until_respawned(FoundEngine::AGatewaysOwn, true));
        assert!(!keyless_until_respawned(
            FoundEngine::AnotherStarters,
            false
        ));
        assert!(!keyless_until_respawned(FoundEngine::None, false));
    }

    /// A headless restart leaves a gateway's own engines running. Adopted
    /// keyless, one would read every paired device as unattested. So it is
    /// brought up as ours, and the idle re-key gives it a key.
    #[test]
    fn a_surviving_engine_a_gateway_spawned_is_taken_back() {
        let empty = HashSet::new();
        assert_eq!(
            boot_action(&workspace("lazy", false), FoundEngine::AGatewaysOwn, &empty),
            BootAction::Start
        );
    }

    // ── Refusing a restore whose address is taken ────────────────────────────

    /// A workspace created as "personal" and later renamed to "personaal" still
    /// holds `/personal/`. The refusal must not name a workspace the picker
    /// does not list.
    #[test]
    fn the_refusal_names_the_workspace_the_user_can_see() {
        let msg = address_taken_message("personal", "personaal");
        assert!(msg.contains("personaal"), "{msg}");
        assert!(msg.contains("/personal/"), "{msg}");
        assert!(
            !msg.contains("named \"personal\""),
            "must not claim a name no workspace has: {msg}",
        );
    }

    // A restore holds its name for minutes with nothing in the registry to show
    // for it, so create and rename consult the running slot as well. Without
    // that, a rename during a restore lands a duplicate at commit time.
    #[test]
    fn an_in_flight_restore_reserves_its_name_the_same_way_the_registry_does() {
        let reserved = Some("Personal Notes".to_string());
        for probe in ["Personal Notes", "personal notes", "  PERSONAL NOTES  "] {
            assert!(names_match(&reserved, probe), "probe {probe:?}");
        }
        assert!(!names_match(&reserved, "something else"));
        // No restore running reserves nothing.
        assert!(!names_match(&None, "Personal Notes"));
    }

    #[test]
    fn the_restore_reservation_refusal_offers_waiting_as_the_other_way_out() {
        let msg = name_being_restored_message("personal");
        assert!(msg.contains("\"personal\""), "{msg}");
        assert!(msg.contains("restore in progress"), "{msg}");
        assert!(msg.contains("wait"), "{msg}");
    }

    #[test]
    fn the_duplicate_name_refusal_quotes_the_name_as_stored() {
        // The match is case- and space-insensitive, so typing "PersonAAA" must
        // be answered with the "personaaa" the picker actually lists.
        let msg = name_taken_message("personaaa");
        assert!(msg.contains("\"personaaa\""), "{msg}");
        assert!(msg.contains("different name"), "{msg}");
    }

    #[test]
    fn the_refusal_states_both_ways_out() {
        let msg = address_taken_message("work", "work");
        assert!(msg.contains("different name"), "{msg}");
        assert!(msg.contains("delete"), "{msg}");
    }

    // Stop must stick. A workspace the user stopped is not running at teardown,
    // so it is not in the record, and nothing else may start it.
    #[test]
    fn a_stopped_workspace_stays_stopped() {
        let restore: HashSet<String> = ["other".to_string()].into_iter().collect();
        assert_eq!(
            boot_action(&workspace("stopped", false), FoundEngine::None, &restore),
            BootAction::Leave
        );
        assert_eq!(
            boot_action(
                &workspace("stopped", false),
                FoundEngine::None,
                &HashSet::new()
            ),
            BootAction::Leave
        );
    }

    #[tokio::test]
    async fn disposable_router_refuses_external_workspace_and_reload_controls() {
        let root = tempfile::tempdir().unwrap();
        let scope = lucidos_home::disposable::Scope::create(&root.path().join("run")).unwrap();
        let mut state = GatewayState::for_tests();
        Arc::get_mut(&mut state.inner).unwrap().disposable = Some(scope);
        assert!(state.reload_gateway(None).is_err());
        let app = gateway_router(state);
        for path in [
            "/~/api/v1/control/workspaces/adopt",
            "/~/api/v1/control/gateway/reload",
            "/~/api/v1/remote-gateways",
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("x-lucidos-local-token", "test-local-token")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"dir":"/tmp/external","name":"external"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        }
    }

    /// The disposable boundary admits these mutations, and authentication
    /// behind it must still refuse an unpaired caller without side effects.
    #[tokio::test]
    async fn disposable_router_refuses_unauthenticated_mutations_without_state_change() {
        let root = tempfile::tempdir().unwrap();
        let scope = lucidos_home::disposable::Scope::create(&root.path().join("run")).unwrap();
        let mut state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
        Arc::get_mut(&mut state.inner).unwrap().disposable = Some(scope);
        register_stopped(&state, root.path(), "smoke");
        state
            .seed_device_for_test(auth::PairedDevice {
                id: "device-1".into(),
                label: "My iPhone".into(),
                credential_digest: auth::digest("cred-abc"),
                paired_at: "2020-01-01T00:00:00Z".into(),
                last_seen_at: None,
            })
            .unwrap();
        let registry_before = state.registered_workspaces();
        let app = gateway_router(state.clone());
        for (method, path, content_type, body) in [
            (
                "POST",
                "/~/api/v1/control/restore-uploads",
                "application/offset+octet-stream",
                "",
            ),
            (
                "PATCH",
                "/~/api/v1/control/restore-uploads/0123abcd",
                "application/offset+octet-stream",
                "chunk",
            ),
            (
                "POST",
                "/~/api/v1/control/workspaces/restore",
                "application/json",
                r#"{"upload":"0123abcd","name":"restored"}"#,
            ),
            (
                "POST",
                "/~/api/v1/auth/pairing-requests/req-1/allow",
                "application/json",
                "",
            ),
            (
                "DELETE",
                "/~/api/v1/auth/devices/device-1",
                "application/json",
                "",
            ),
            (
                "POST",
                "/~/api/v1/control/workspaces/smoke/restart",
                "application/json",
                "",
            ),
            (
                "PUT",
                "/~/api/v1/auth/devices/device-1/name",
                "application/json",
                r#"{"name":"Renamed"}"#,
            ),
            (
                "POST",
                "/~/api/v1/auth/device-names/import",
                "application/json",
                r#"{"devices":[{"device_id":"device-1","name":"Imported"}]}"#,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .header("content-type", content_type)
                        .header("upload-length", "5")
                        .header("upload-offset", "0")
                        .header("tus-resumable", "1.0.0")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
        }
        assert_eq!(state.paired_devices().devices.len(), 1);
        assert!(state
            .directory()
            .device_identities()
            .iter()
            .all(|device| device.name.is_none()));
        assert!(state.pairing_requests().is_empty());
        assert!(!crate::restore_upload::restore_uploads_path(state.app_data()).exists());
        assert_eq!(state.registered_workspaces(), registry_before);
        assert!(state.route("smoke").is_none());
    }

    #[tokio::test]
    async fn disposable_router_admits_shell_and_device_name_reads_only_for_a_paired_caller() {
        let root = tempfile::tempdir().unwrap();
        let scope = lucidos_home::disposable::Scope::create(&root.path().join("run")).unwrap();
        let mut state = GatewayState::for_tests();
        Arc::get_mut(&mut state.inner).unwrap().disposable = Some(scope);
        let app = gateway_router(state);
        for path in [
            "/~/api/v1/control/badge-events",
            "/~/api/v1/control/slowness",
            "/~/api/v1/auth/device-names",
            "/~/api/v1/auth/device-directory",
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    /// The 0.70.1 disposable picker answered its document and refused every
    /// resource the document names, so the page could never render.
    #[tokio::test]
    async fn disposable_router_serves_every_resource_the_picker_names() {
        let root = tempfile::tempdir().unwrap();
        let dist = root.path().join("dist");
        for (file, body) in [
            (
                "index.html",
                r#"<!DOCTYPE html><html><head><link rel="icon" href="favicon.svg"><link rel="apple-touch-icon" href="icons/apple-touch-icon.png"><link rel="apple-touch-startup-image" href="splash/splash-750x1334.png"><link rel="stylesheet" href="assets/index-AbC.css"><script type="module" src="assets/index-AbC.js"></script></head><body></body></html>"#,
            ),
            ("favicon.svg", "<svg/>"),
            ("icons/apple-touch-icon.png", "png"),
            ("splash/splash-750x1334.png", "png"),
            ("assets/index-AbC.css", "body{}"),
            ("assets/index-AbC.js", "export {}"),
            (
                "manifest.json",
                r#"{"name":"Lucidos","icons":[{"src":"icons/apple-touch-icon.png"}]}"#,
            ),
        ] {
            let path = dist.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let scope = lucidos_home::disposable::Scope::create(&root.path().join("run")).unwrap();
        let mut state = GatewayState::for_tests_with_static_dir(Some(dist));
        Arc::get_mut(&mut state.inner).unwrap().disposable = Some(scope);
        let app = gateway_router(state);
        let get = |path: String| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        axum::http::Request::get(&path)
                            .header("sec-fetch-dest", "document")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&body).into_owned())
            }
        };
        let (status, html) = get("/~/".into()).await;
        assert_eq!(status, StatusCode::OK);
        let named: Vec<String> = html
            .split(['"', '\''])
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|pair| pair[0].ends_with("href=") || pair[0].ends_with("src="))
            .map(|pair| pair[1].to_string())
            .filter(|value| !value.starts_with('/') && !value.contains(':'))
            .collect();
        assert!(named.len() >= 5, "{named:?}");
        for path in named
            .into_iter()
            .chain(["manifest.json".into(), "api/v1/auth/session".into()])
        {
            let (status, body) = get(format!("/~/{path}")).await;
            assert_eq!(status, StatusCode::OK, "/~/{path}: {body}");
        }
    }

    /// A worktree-rooted engine binary is refused at boot with the corrective
    /// command (ADR 0021).
    #[test]
    fn validate_engine_bin_errors_on_coding_agent_worktree() {
        // The published launch path a worktree `-b` produces (ADR 0063).
        let path =
            Path::new("/w/dev/.lucidos/worktrees/thread-abc/.launch/debug/plain/lucidos-engine");
        let err = validate_engine_bin(path).expect_err("worktree engine bin must error");
        let msg = err.to_string();
        assert!(msg.contains("coding-agent worktree"), "{msg}");
        assert!(
            msg.contains("web-dev.sh"),
            "message must be actionable: {msg}"
        );
        // Fires before the existence check, so an already-deleted orphaned
        // worktree still reports the real reason rather than "does not exist".
        assert!(!msg.contains("does not exist"), "{msg}");
    }

    #[test]
    fn validate_engine_bin_errors_on_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("lucidos-engine");
        let err = validate_engine_bin(&missing).expect_err("missing engine must error");
        let msg = err.to_string();
        assert!(msg.contains("does not exist"), "{msg}");
        assert!(
            msg.contains(missing.to_str().unwrap()),
            "names the path: {msg}"
        );
    }

    #[test]
    fn validate_engine_bin_errors_on_directory() {
        let dir = tempfile::tempdir().unwrap();
        let err = validate_engine_bin(dir.path()).expect_err("a dir is not a regular file");
        assert!(err.to_string().contains("not a regular file"));
    }

    #[cfg(unix)]
    #[test]
    fn validate_engine_bin_errors_on_non_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("lucidos-engine");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = validate_engine_bin(&bin).expect_err("non-exec must error");
        assert!(err.to_string().contains("not executable"));
    }

    #[cfg(unix)]
    #[test]
    fn validate_engine_bin_accepts_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("lucidos-engine");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(validate_engine_bin(&bin).is_ok());
    }

    #[test]
    fn resolve_static_dir_requires_index_html_when_packaged() {
        let dir = tempfile::tempdir().unwrap();
        // packaged + dir exists but no index.html → fatal, naming the path.
        let err = resolve_static_dir(Some(dir.path().to_path_buf()), true)
            .expect_err("missing index.html must error when packaged");
        assert!(err.to_string().contains("index.html"), "{err}");
    }

    #[test]
    fn resolve_static_dir_tolerates_missing_index_in_dev() {
        // Dev boots the gateway before the frontend build, so a missing
        // index.html must NOT abort — it returns the dir and warns.
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_static_dir(Some(dir.path().to_path_buf()), false)
            .expect("dev with no index.html yet must not abort");
        assert_eq!(resolved.as_deref(), Some(dir.path()));
    }

    #[test]
    fn resolve_static_dir_accepts_dir_with_index() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), b"<html>").unwrap();
        let resolved = resolve_static_dir(Some(dir.path().to_path_buf()), true).unwrap();
        assert_eq!(resolved.as_deref(), Some(dir.path()));
    }

    #[test]
    fn resolve_static_dir_unset_is_fatal_when_packaged_but_ok_in_dev() {
        assert!(
            resolve_static_dir(None, true).is_err(),
            "packaged build with no static dir must fail fast"
        );
        assert!(
            matches!(resolve_static_dir(None, false), Ok(None)),
            "dev with no static dir is allowed (picker reports 'no frontend configured')"
        );
    }

    #[test]
    fn head_tags_are_inserted_after_head() {
        let html =
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body>x</body></html>";
        let out = inject_head_tags(html, "<base href=\"/~/\">");
        assert!(out.contains("<head><base href=\"/~/\"><meta charset=\"utf-8\">"));
    }

    #[test]
    fn head_tags_survive_attributes_on_head() {
        let html = "<head data-x=\"1\"><title>t</title></head>";
        let out = inject_head_tags(html, "<base href=\"/dev/\">");
        assert!(out.contains("<head data-x=\"1\"><base href=\"/dev/\"><title>"));
    }

    /// The app's real shell, so the ordering test below measures the document
    /// the gateway actually serves rather than a fixture that can drift from it.
    const APP_INDEX_HTML: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lucidos-app/index.html"
    ));

    /// The stamped marker tag, as the document carries it.
    fn marker_tag() -> String {
        format!("<meta name=\"{PAIRING_SHELL_META_NAME}\" content=\"1\">")
    }

    #[test]
    fn only_the_pairing_shell_marks_the_document() {
        let picker = stamp_picker_shell(APP_INDEX_HTML, false, APP_MANIFEST_JSON);
        let pairing = stamp_picker_shell(APP_INDEX_HTML, true, APP_MANIFEST_JSON);
        assert!(
            !picker.contains(&marker_tag()),
            "the ordinary picker must not wear the marker, or auto-open dies for everyone"
        );
        assert!(pairing.contains(&marker_tag()));
        assert!(
            pairing.contains(&format!("<base href=\"/{SIGIL}/\">")),
            "the pairing screen still needs the sigil base for its assets"
        );
    }

    #[test]
    fn pairing_shell_never_retransmits_the_credential() {
        let scanned = stamp_picker_shell(APP_INDEX_HTML, false, APP_MANIFEST_JSON);
        assert!(!scanned.contains("manifest.json?pair="));
        assert!(scanned.contains("id=\"lucidos-pairing-manifest\""));
        assert_eq!(scanned.matches("rel=\"manifest\"").count(), 1);
    }

    #[test]
    fn the_pairing_marker_precedes_the_cold_start_fast_path() {
        let pairing = stamp_picker_shell(APP_INDEX_HTML, true, APP_MANIFEST_JSON);
        let marker = pairing
            .find(&marker_tag())
            .expect("the pairing shell carries the marker");
        let fast_path = pairing
            .find("lucidos-last-workspace")
            .expect("index.html still has the cold-start fast path");
        assert!(
            marker < fast_path,
            "the marker must be parsed before the redirect it stands down"
        );
    }

    /// The document's readers match on a name this crate chooses, and neither
    /// side compiles against the other. So a rename here goes silent: the
    /// gateway stamps a tag nothing looks for, and the loop comes back.
    #[test]
    fn the_documents_own_guard_reads_the_name_this_crate_stamps() {
        assert!(
            APP_INDEX_HTML.contains(&format!("meta[name=\"{PAIRING_SHELL_META_NAME}\"]")),
            "index.html's cold-start fast path must query the name stamped above"
        );
    }

    #[test]
    fn head_tags_are_prepended_when_there_is_no_head() {
        let html = "<p>no head here</p>";
        let out = inject_head_tags(html, "<base href=\"/~/\">");
        assert!(out.starts_with("<base href=\"/~/\"><p>"));
    }

    fn request_with_headers(headers: &[(&str, &str)]) -> axum::extract::Request {
        let mut builder = axum::extract::Request::builder()
            .method(Method::GET)
            .uri("/dev/");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[test]
    fn document_navigation_wakes_stopped_workspace() {
        let req = request_with_headers(&[
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
            (header::ACCEPT.as_str(), "text/html,application/xhtml+xml"),
        ]);
        assert_eq!(classify_navigation(&req), Navigation::Document);
    }

    #[test]
    fn html_accept_falls_back_for_browsers_without_fetch_metadata() {
        let req = request_with_headers(&[(header::ACCEPT.as_str(), "text/html,*/*;q=0.8")]);
        assert_eq!(classify_navigation(&req), Navigation::Document);
    }

    #[test]
    fn api_fetch_does_not_wake_stopped_workspace() {
        let req =
            request_with_headers(&[("sec-fetch-mode", "cors"), (header::ACCEPT.as_str(), "*/*")]);
        assert_eq!(classify_navigation(&req), Navigation::Other);
    }

    #[test]
    fn sse_reconnect_does_not_wake_stopped_workspace() {
        let req = request_with_headers(&[(header::ACCEPT.as_str(), "text/event-stream")]);
        assert_eq!(classify_navigation(&req), Navigation::Other);
    }

    /// A widget iframe navigates and accepts HTML, yet it belongs to a page
    /// that is already open.
    #[test]
    fn a_nested_frame_is_not_a_document_navigation() {
        for dest in ["iframe", "frame"] {
            let req = request_with_headers(&[
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", dest),
                (header::ACCEPT.as_str(), "text/html,application/xhtml+xml"),
            ]);
            assert_eq!(classify_navigation(&req), Navigation::Frame, "{dest}");
        }
    }

    #[tokio::test]
    async fn a_frame_waits_for_a_stopped_workspace_rather_than_starting_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "dev".into(),
                "Dev".into(),
                51997,
            ))
            .unwrap();

        let request = axum::extract::Request::builder()
            .method("GET")
            .uri("/dev/app/clock/")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "iframe")
            .header(header::ACCEPT, "text/html")
            .body(axum::body::Body::empty())
            .unwrap();
        // Straight to `fallback`: the device gate is not under test here.
        let response = fallback(State(state), request).await;

        // Only the lazy-start branch stamps the boot splash, so its absence
        // is the proof that nothing started.
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            response.headers().get("x-lucidos-boot-splash").is_none(),
            "a frame must never get the boot splash"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains(r#"http-equiv="refresh""#),
            "the frame reloads itself, to land once someone starts the workspace"
        );
    }

    /// The two sibling cases the stopped marker must keep apart: a registered
    /// stopped workspace says so, and starts nothing for a health probe.
    #[tokio::test]
    async fn a_health_probe_of_a_stopped_workspace_is_marked_stopped_and_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "dev".into(),
                "Dev".into(),
                51996,
            ))
            .unwrap();

        let request = axum::extract::Request::builder()
            .method("GET")
            .uri("/dev/api/v1/health")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = fallback(State(state.clone()), request).await;

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(WORKSPACE_STATE_HEADER).unwrap(),
            WORKSPACE_STOPPED
        );
        tokio::task::yield_now().await;
        assert!(
            state.inner.stacks.lock().await.is_empty(),
            "an open tab's health poll must never undo Stop"
        );
        assert!(state.inner.starting.lock().await.is_empty());
    }

    #[tokio::test]
    async fn remote_contract_reads_preserve_stop_and_explicit_opens_report_startup_data() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "dev".into(),
                "Dev".into(),
                51996,
            ))
            .unwrap();
        let response = engine_client_contract(&state, "dev", false).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers()[WORKSPACE_STATE_HEADER],
            WORKSPACE_STOPPED
        );
        assert!(state.inner.starting.lock().await.is_empty());
        assert!(state.route("dev").is_none());

        // An already scheduled start prevents this fixture from provisioning a
        // real engine. The explicit open must still return typed startup data.
        state.inner.starting.lock().await.insert("dev".into());
        let response = engine_client_contract(&state, "dev", true).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let startup: crate::remote_browser::RemoteStartup = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(startup.label, state.boot_splash_label("dev"));
        assert!(!String::from_utf8_lossy(&bytes).contains("<script"));
        tokio::task::yield_now().await;
        assert!(state.route("dev").is_none());
    }

    #[tokio::test]
    async fn an_unknown_workspace_is_never_marked_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        let request = axum::extract::Request::builder()
            .method("GET")
            .uri("/nowhere/api/v1/health")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = fallback(State(state), request).await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(WORKSPACE_STATE_HEADER).is_none());
    }

    /// A workspace whose route is set but whose engine never answers, and a
    /// widget frame asking it for its document.
    fn routed_but_unreachable() -> (GatewayState, tempfile::TempDir, axum::extract::Request) {
        // Short, under /tmp, so the engine socket path fits.
        let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state.set_route_for_test(
            "dev",
            lucidos_gateway_base::engine_hop::test_engine::unreachable(&dir),
        );
        let request = axum::extract::Request::builder()
            .method("GET")
            .uri("/dev/app/clock/")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "iframe")
            .body(axum::body::Body::empty())
            .unwrap();
        (state, dir, request)
    }

    /// Assert `frame` is the quiet frame page, reloading at the cadence the
    /// full-screen page for the same boot state advertises.
    async fn assert_quiet_frame_page_at_the_pace_of(frame: Response, full_screen: Response) {
        assert_eq!(frame.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(frame.headers().get("x-lucidos-boot-splash").is_none());
        let pace = full_screen
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .to_string();
        assert_eq!(frame.headers().get(header::RETRY_AFTER).unwrap(), &pace);
        let body = axum::body::to_bytes(frame.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&body);
        assert!(!html.contains("boot-splash"), "{html}");
        assert!(
            html.contains(&format!(r#"<meta http-equiv="refresh" content="{pace}">"#)),
            "{html}"
        );
    }

    /// The failed page never refreshes, because reloading cannot fix the boot.
    /// A frame has no escape link, so it keeps a slow reload to recover once
    /// someone fixes the workspace, and shows nothing meanwhile.
    #[tokio::test]
    async fn a_frame_reloads_slowly_once_the_boot_has_failed() {
        let (state, _dir, request) = routed_but_unreachable();
        let message = "A newer Lucidos migrated this database.";
        state.set_boot_failure("dev", BootFailure::terminal(message));

        let response = fallback(State(state), request).await;

        assert_quiet_frame_page_at_the_pace_of(response, proxy::failed_page(message)).await;
    }

    #[tokio::test]
    async fn a_stopped_workspace_retries_after_a_terminal_failure_on_open() {
        let root = tempfile::tempdir().unwrap();
        let scope = lucidos_home::disposable::Scope::create(&root.path().join("run")).unwrap();
        let mut state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
        Arc::get_mut(&mut state.inner).unwrap().disposable = Some(scope);
        register_stopped(&state, root.path(), "dev");
        let previous = "Previous diagnostic boot failure.";
        state.set_boot_failure("dev", BootFailure::terminal(previous));
        let req = axum::http::Request::get("/dev/")
            .header("sec-fetch-dest", "document")
            .body(Body::empty())
            .unwrap();
        let response = fallback(State(state.clone()), req).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains(r#"data-poll-secs="2""#), "{html}");
        tokio::time::timeout(Duration::from_secs(5), async {
            while state
                .boot_failure("dev")
                .is_some_and(|failure| failure.message() == previous)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("opening the workspace must retry the scoped provision");
        let failure = state.boot_failure("dev").unwrap();
        assert!(failure.is_terminal());
        assert_ne!(failure.message(), previous);
        assert!(state.route("dev").is_none());
        assert!(state.running_engine_addresses().await.is_empty());
        let api_req = axum::http::Request::get("/dev/api/v1/health")
            .body(Body::empty())
            .unwrap();
        let api_response = fallback(State(state.clone()), api_req).await;
        assert_eq!(api_response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            api_response
                .headers()
                .get(WORKSPACE_STATE_HEADER)
                .and_then(|value| value.to_str().ok()),
            Some(WORKSPACE_STOPPED)
        );
    }

    #[tokio::test]
    async fn a_frame_slows_its_reload_once_the_boot_has_stalled() {
        let (state, _dir, request) = routed_but_unreachable();
        let since = Instant::now()
            .checked_sub(BOOT_ESCAPE_BUDGET + Duration::from_secs(1))
            .expect("the host has been up past the escape budget");
        state.inner.boot_phases.write().unwrap().insert(
            "dev".into(),
            BootProgress {
                phase: BootPhase::StartingEngine,
                since,
            },
        );

        let response = fallback(State(state), request).await;

        assert_quiet_frame_page_at_the_pace_of(response, proxy::stalled_page()).await;
    }

    /// An engine that kept exiting before it could report why. The give-up
    /// must still be terminal, or both boot pages poll forever.
    #[test]
    fn giving_up_is_terminal_with_or_without_a_recorded_cause() {
        assert!(failure_at_give_up(None, 5).is_terminal());
        let retrying = BootFailure::retrying("The Docker daemon is not running yet.", 5, 5);
        assert!(failure_at_give_up(Some(&retrying), 5).is_terminal());
        let terminal = BootFailure::terminal("A newer Lucidos migrated this database.");
        assert_eq!(failure_at_give_up(Some(&terminal), 5), terminal);
    }

    /// The last attempt of the budget latches, so it must drop the retry
    /// promise the same way the supervisor's give-up does.
    #[test]
    fn a_spent_budget_latches_on_the_give_up_message() {
        let state = GatewayState::for_tests();
        let e = lucidos_gateway_storage::postgres::ProvisionError::transient(
            "The Docker daemon is not running yet.",
        );
        let action = state.record_provision_failure("dev", &e, RESTART_CAP);
        assert_eq!(action, ProvisionFailureAction::Latch);
        let expected =
            BootFailure::retrying(&e.message, RESTART_CAP, RESTART_CAP).gave_up(RESTART_CAP);
        assert_eq!(state.boot_failure("dev"), Some(expected));

        // A failure no retry can fix keeps its own words.
        let e = lucidos_gateway_storage::postgres::ProvisionError::terminal("No docker on PATH.");
        state.record_provision_failure("ws", &e, 1);
        assert_eq!(
            state.boot_failure("ws"),
            Some(BootFailure::terminal(&e.message))
        );
    }

    /// An engine report can land after the supervisor read the map. Its
    /// specific cause must survive the generic give-up.
    #[test]
    fn a_give_up_never_buries_a_terminal_report() {
        let state = GatewayState::for_tests();
        let reported = BootFailure::terminal("A newer Lucidos migrated this database.");
        state.set_boot_failure("dev", reported.clone());
        let kept = state.record_give_up("dev", BootFailure::gave_up_without_cause());
        assert_eq!(kept, reported);
        assert_eq!(state.boot_failure("dev"), Some(reported));

        let retrying = BootFailure::retrying("The Docker daemon is not running yet.", 5, 5);
        state.set_boot_failure("ws", retrying.clone());
        let promoted = retrying.gave_up(5);
        assert_eq!(state.record_give_up("ws", promoted.clone()), promoted);
        assert_eq!(state.boot_failure("ws"), Some(promoted));
    }

    /// Locks the exact redirect target the frontend guard depends on: the sigil
    /// plus `?pick`. The PWA cold-start head redirect opens the remembered
    /// workspace with no existence check. `?pick` makes it stand down, so the
    /// picker renders instead of looping.
    #[test]
    fn unknown_slug_document_nav_redirects_to_picker_list() {
        let resp = redirect(&format!("/{SIGIL}/?pick"));
        assert!(resp.status().is_redirection());
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert_eq!(location, "/~/?pick");
    }

    #[test]
    fn permissive_cors_is_disabled_unless_explicitly_enabled() {
        for value in [None, Some(""), Some("0"), Some("false"), Some("off")] {
            assert!(!permissive_cors_enabled_value(value), "value: {value:?}");
        }
        for value in [Some("1"), Some("true"), Some("yes"), Some("on")] {
            assert!(permissive_cors_enabled_value(value), "value: {value:?}");
        }
    }

    /// The bundled manifest's relative `scope: "."` would scope the installed
    /// picker PWA to `/~/`. Opening a workspace then leaves the scope and iOS
    /// opens an in-app browser, so the picker manifest must scope to `/`.
    #[test]
    fn picker_manifest_widens_scope_and_starts_at_picker() {
        // The real bundled shape: relative start_url, scope and icons.
        let source = r#"{
            "name": "Lucidos",
            "short_name": "Lucidos",
            "start_url": ".",
            "scope": ".",
            "display": "standalone",
            "icons": [{ "src": "icons/icon-192.png", "sizes": "192x192", "type": "image/png" }]
        }"#;
        let out: serde_json::Value =
            serde_json::from_str(&gateway_manifest_json(source, "/~/", "/~/")).expect("valid JSON");

        // Scope covers the whole origin; start_url and id are the picker.
        assert_eq!(out["scope"], "/");
        assert_eq!(out["start_url"], "/~/");
        assert_eq!(out["id"], "/~/");
        // Everything else is preserved. Icons stay relative, and resolve
        // against `/~/manifest.json`.
        assert_eq!(out["name"], "Lucidos");
        assert_eq!(out["display"], "standalone");
        assert_eq!(out["icons"][0]["src"], "icons/icon-192.png");
    }

    /// The bundled manifest, so this measures what the gateway really re-stamps.
    const APP_MANIFEST_JSON: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lucidos-app/public/manifest.json"
    ));

    #[test]
    fn a_scanned_manifest_launches_at_the_code_and_keeps_one_identity() {
        let out: serde_json::Value = serde_json::from_str(&gateway_manifest_json(
            APP_MANIFEST_JSON,
            &picker_start_url(Some("01234567")),
            &format!("/{SIGIL}/"),
        ))
        .expect("valid JSON");

        // The launch URL carries the code, so a fresh install pairs itself.
        assert_eq!(out["start_url"], "/~/#pair=01234567");
        // The identity does NOT move with it. A per-code id reads as a
        // different app, and installs a second icon.
        assert_eq!(out["id"], "/~/");
        assert_eq!(out["scope"], "/");
    }

    #[test]
    fn a_manifest_asked_for_no_code_is_the_one_every_installed_client_already_has() {
        // Every installed PWA refetches this. A diff here can re-scope or
        // re-prompt an install that was working.
        let picker = format!("/{SIGIL}/");
        assert_eq!(picker_start_url(None), picker);
        assert_eq!(
            gateway_manifest_json(APP_MANIFEST_JSON, &picker_start_url(None), &picker),
            gateway_manifest_json(APP_MANIFEST_JSON, &picker, &picker),
        );
    }

    /// The end-to-end grammar check: a query the caller controls, all the way
    /// to the string inside the served JSON.
    #[test]
    fn nothing_but_a_minted_token_reaches_a_stamped_start_url() {
        for query in [
            "pair=abc",
            "pair=0123456",
            "pair=012345678",
            "pair=0123456\"",
            "pair=01234567\"}",
            "pair=../../etc",
            "pair=ldp_abcdefghijklmnopqrstuvwxy\"",
            "pair=",
        ] {
            let code = pairing_qr::pairing_token_in_query(Some(query));
            assert_eq!(code, None, "{query} was accepted");
            assert_eq!(picker_start_url(code), format!("/{SIGIL}/"));
        }

        for token in ["01234567", "ldp_abcdefghijklmnopqrstuvwxyz"] {
            let query = format!("pair={token}");
            let code = pairing_qr::pairing_token_in_query(Some(&query));
            let out: serde_json::Value = serde_json::from_str(&gateway_manifest_json(
                APP_MANIFEST_JSON,
                &picker_start_url(code),
                &format!("/{SIGIL}/"),
            ))
            .expect("valid JSON");
            let start_url = out["start_url"].as_str().expect("a string start_url");
            let tail = start_url
                .strip_prefix(&format!("/{SIGIL}/#pair="))
                .expect("the token sits in the fragment");
            assert_eq!(tail, token);
        }
    }

    fn seed_expired_boot_window(state: &GatewayState, id: &str) -> Instant {
        let since = Instant::now() - BOOT_ESCAPE_BUDGET;
        state.inner.boot_phases.write().unwrap().insert(
            id.into(),
            BootProgress {
                phase: BootPhase::Recovering,
                since,
            },
        );
        since
    }

    #[tokio::test]
    async fn boot_phase_control_route_updates_only_an_open_window() {
        use tower::ServiceExt as _;

        let state = GatewayState::for_tests();
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "sample".into(),
                "Sample".into(),
                51999,
            ))
            .unwrap();
        let app = crate::control::router().with_state(state.clone());
        let report = |id: &str| {
            app.clone().oneshot(
                axum::extract::Request::builder()
                    .method("POST")
                    .uri(format!("/workspaces/{id}/boot-phase"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(r#"{"phase":"migrating"}"#))
                    .unwrap(),
            )
        };

        let since = seed_expired_boot_window(&state, "sample");
        assert_eq!(
            report("sample").await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        {
            let phases = state.inner.boot_phases.read().unwrap();
            assert_eq!(phases["sample"].phase, BootPhase::Migrating);
            assert_eq!(phases["sample"].since, since);
        }
        state.clear_runtime_state("sample");
        for id in ["sample", "unknown"] {
            assert_eq!(report(id).await.unwrap().status(), StatusCode::NO_CONTENT);
            assert_eq!(
                state.boot_elapsed(id),
                None,
                "a report started a window for {id}"
            );
        }
    }

    #[tokio::test]
    async fn cold_provisioning_replaces_an_expired_boot_window() {
        let root = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(root.path().into()));
        // Fail validation when provisioning resumes, before touching Postgres.
        let ws = Workspace::gateway_provisioned("invalid id".into(), "Sample".into(), 51999);
        seed_expired_boot_window(&state, &ws.id);
        let lock = state.inner.storage.pg_lock.lock().await;
        let mut start =
            std::pin::pin!(state.provision_and_start(&ws, root.path(), EngineStart::AdoptOrStart));
        assert!(futures::poll!(&mut start).is_pending());
        assert!(state.boot_elapsed(&ws.id).unwrap() < BOOT_ESCAPE_BUDGET);
        drop(lock);
        assert!(start.await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn requested_respawn_replaces_an_expired_boot_window() {
        let (_tmp, dir) = reap_scratch_dir();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.clone()));
        let mut stack = reap_test_stack(None, dir);
        // Pause provisioning long enough to inspect the window.
        let id = stack.ws.id.clone();
        seed_expired_boot_window(&state, &id);
        let operation = state.workspace_operation(&id).await;
        let _lock = state.inner.storage.pg_lock.lock().await;
        let mut restart = std::pin::pin!(state.respawn_requested(&mut stack, &operation));
        assert!(futures::poll!(&mut restart).is_pending());
        assert!(state.boot_elapsed(&id).unwrap() < BOOT_ESCAPE_BUDGET);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn automatic_respawn_preserves_the_boot_window_and_leaves_a_successor_alone() {
        let (_tmp, dir) = reap_scratch_dir();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.clone()));
        let mut successor = spawn_stand_in_engine_binary(&dir);
        let _waiting = lucidos_owner_lock::OwnerLock::acquire(
            &lucidos_owner_lock::engine::successor_lock_path(&dir),
        )
        .unwrap();
        std::fs::write(
            lucidos_owner_lock::engine::successor_pid_path(&dir),
            successor.id().to_string(),
        )
        .unwrap();
        let mut stack = reap_test_stack(None, dir);
        let id = stack.ws.id.clone();
        let since = seed_expired_boot_window(&state, &id);
        let _lock = state.inner.storage.pg_lock.lock().await;
        let mut retry = std::pin::pin!(state.respawn_stack(&mut stack, RespawnWindow::Preserve));
        assert!(futures::poll!(&mut retry).is_pending());

        // Give a misdirected SIGUSR1 time to terminate the fixture.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let survived = matches!(successor.try_wait(), Ok(None));
        if survived {
            let _ = successor.kill();
            let _ = successor.wait();
        }
        assert!(survived, "an automatic retry stopped a live successor");

        let phases = state.inner.boot_phases.read().unwrap();
        assert_eq!(phases[&id].since, since);
        assert_eq!(phases[&id].phase, BootPhase::ProvisioningDatabase);
    }

    #[test]
    fn boot_phase_updates_do_not_reopen_the_boot_window() {
        let state = GatewayState::for_tests();
        state.set_boot_phase("dev", BootPhase::ProvisioningDatabase);
        let since = state.inner.boot_phases.read().unwrap()["dev"].since;
        while Instant::now() == since {
            std::thread::yield_now();
        }
        let elapsed_before = since.elapsed();

        state.set_boot_phase("dev", BootPhase::Migrating);

        {
            let phases = state.inner.boot_phases.read().unwrap();
            assert_eq!(phases["dev"].phase, BootPhase::Migrating);
            assert_eq!(phases["dev"].since, since);
        }
        assert!(state.boot_elapsed("dev").unwrap() >= elapsed_before);
    }

    #[test]
    fn boot_window_stalled_only_past_budget() {
        // No boot window (healthy / stopped) is never stalled.
        assert!(!boot_window_stalled(None));
        // Within budget → still the auto-refreshing starting splash.
        assert!(!boot_window_stalled(Some(Duration::from_secs(0))));
        assert!(!boot_window_stalled(Some(
            BOOT_ESCAPE_BUDGET - Duration::from_secs(1)
        )));
        // At/past budget → escape to the manual "Back to workspaces" page.
        assert!(boot_window_stalled(Some(BOOT_ESCAPE_BUDGET)));
        assert!(boot_window_stalled(Some(
            BOOT_ESCAPE_BUDGET + Duration::from_secs(60)
        )));
    }

    #[test]
    fn sum_unread_skips_unknown_counts() {
        // Empty / all-unknown → 0 (no running workspace contributes a badge).
        assert_eq!(sum_unread(Vec::<Option<u64>>::new()), 0);
        assert_eq!(sum_unread([None, None]), 0);
        // A stopped/unreachable workspace (None) contributes 0, not a stale value.
        assert_eq!(sum_unread([Some(3), None, Some(4)]), 7);
        assert_eq!(sum_unread([Some(0), Some(2)]), 2);
    }

    #[tokio::test]
    async fn workspace_manifest_keeps_identity_but_launches_picker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("manifest.json"), APP_MANIFEST_JSON).unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));

        for workspace_url in ["/dev/", "/dev@peer/"] {
            let response = serve_workspace_manifest(&state, workspace_url);
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let out: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(out["scope"], "/");
            assert_eq!(out["start_url"], "/~/");
            assert_eq!(out["id"], workspace_url);
            assert_eq!(out["display"], "standalone");
        }
    }

    #[test]
    fn picker_manifest_degrades_on_unparseable_source() {
        // A missing/garbage manifest must still carry the picker scope so the
        // in-app-navigation fix survives even when the bundle can't be read.
        for source in ["", "not json", "[]", "42"] {
            let out: serde_json::Value =
                serde_json::from_str(&gateway_manifest_json(source, "/~/", "/~/"))
                    .expect("valid JSON");
            assert_eq!(out["scope"], "/", "source: {source:?}");
            assert_eq!(out["start_url"], "/~/", "source: {source:?}");
            assert_eq!(out["id"], "/~/", "source: {source:?}");
        }
    }

    // ── Gateway health-supervisor cull policy (respawn_decision) ───────────
    // The contract these pin: NEVER cull an alive engine. Respawn ONLY a
    // process that has actually exited.

    /// `since_spawn` comfortably past the boot grace, so an established engine.
    /// Also past the respawn backoff, since `BOOT_GRACE` is the larger.
    fn established() -> Duration {
        BOOT_GRACE + Duration::from_secs(1)
    }

    /// [`respawn_decision`] with no terminal boot failure — the ordinary
    /// supervision policy every case below exercises. The terminal-failure
    /// override has its own tests.
    fn decide(
        outcome: ProbeOutcome,
        alive: bool,
        since_spawn: Duration,
        misses: u32,
        restart_attempts: u32,
    ) -> SuperviseAction {
        respawn_decision(
            outcome,
            alive,
            since_spawn,
            misses,
            restart_attempts,
            false,
            EngineKeeper::Gateway,
        )
    }

    /// [`decide`] for an engine the gateway did not start.
    fn decide_external(
        outcome: ProbeOutcome,
        alive: bool,
        since_spawn: Duration,
        misses: u32,
    ) -> SuperviseAction {
        respawn_decision(
            outcome,
            alive,
            since_spawn,
            misses,
            0,
            false,
            EngineKeeper::External,
        )
    }

    /// A reported terminal boot failure short-circuits to Unhealthy on the
    /// FIRST probe: no backoff, no restart cap. Retrying re-runs the identical
    /// failure.
    #[test]
    fn terminal_boot_failure_marks_unhealthy_immediately() {
        for outcome in [
            ProbeOutcome::Slow,
            ProbeOutcome::Unreachable,
            ProbeOutcome::Other,
        ] {
            for alive in [true, false] {
                assert_eq!(
                    respawn_decision(
                        outcome,
                        alive,
                        Duration::ZERO,
                        0,
                        0,
                        true,
                        EngineKeeper::Gateway,
                    ),
                    SuperviseAction::MarkUnhealthy,
                    "outcome={outcome:?} alive={alive} must not be retried",
                );
            }
        }
    }

    /// The override must not hijack a WORKING engine: a healthy probe still wins,
    /// so a stale failure flag can never cull a workspace that came back up.
    #[test]
    fn terminal_boot_failure_never_overrides_a_healthy_probe() {
        assert_eq!(
            respawn_decision(
                ProbeOutcome::Healthy,
                true,
                established(),
                0,
                0,
                true,
                EngineKeeper::Gateway,
            ),
            SuperviseAction::Healthy
        );
    }

    #[test]
    fn healthy_probe_keeps_engine() {
        assert_eq!(
            decide(ProbeOutcome::Healthy, true, established(), 0, 0),
            SuperviseAction::Healthy
        );
    }

    #[test]
    fn alive_within_boot_grace_is_booting_not_culled() {
        // Even with a pile of misses, a live process still cold-booting is spared.
        for outcome in [
            ProbeOutcome::Slow,
            ProbeOutcome::Unreachable,
            ProbeOutcome::Other,
        ] {
            assert_eq!(
                decide(outcome, true, Duration::from_secs(1), 999, 0),
                SuperviseAction::Booting,
                "outcome={outcome:?}"
            );
        }
    }

    #[test]
    fn within_backoff_waits() {
        // Just (re)spawned, not yet healthy → don't respawn again immediately.
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                Duration::from_secs(0),
                99,
                0
            ),
            SuperviseAction::Wait
        );
    }

    #[test]
    fn alive_engine_is_never_culled_regardless_of_outcome_or_misses() {
        // An established, alive engine is never respawned: not on one slow
        // probe, not on a long run of misses, whatever the outcome. Respawning
        // a live engine interrupts its threads and feeds the cross-workspace
        // respawn cascade (ADR 0014).
        for outcome in [
            ProbeOutcome::Slow,
            ProbeOutcome::Unreachable,
            ProbeOutcome::Other,
        ] {
            for misses in [1, 5, 50, 9999] {
                assert_eq!(
                    decide(outcome, true, established(), misses, 0),
                    SuperviseAction::Wait,
                    "outcome={outcome:?} misses={misses}"
                );
            }
        }
    }

    #[test]
    fn alive_engine_at_restart_cap_still_waits_never_unhealthy() {
        // Liveness gates everything: an alive engine is left alone even with
        // the restart cap's worth of attempts accumulated.
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                true,
                established(),
                9999,
                RESTART_CAP
            ),
            SuperviseAction::Wait
        );
    }

    #[test]
    fn unreachable_engine_culled_promptly() {
        // A refused connection is a strong "down" signal, so a small threshold.
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                established(),
                DEAD_MISS_THRESHOLD - 1,
                0
            ),
            SuperviseAction::Wait
        );
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                established(),
                DEAD_MISS_THRESHOLD,
                0
            ),
            SuperviseAction::Respawn
        );
    }

    #[test]
    fn dead_process_uses_the_fast_threshold_even_if_slow() {
        // Probe timed out but the process has EXITED, so treat it as dead
        // rather than busy and let the crash recover promptly.
        assert_eq!(
            decide(
                ProbeOutcome::Slow,
                false,
                established(),
                DEAD_MISS_THRESHOLD,
                0
            ),
            SuperviseAction::Respawn
        );
    }

    /// The gateway replaces its own engines and nobody else's. An eval arm runs
    /// an engine it cannot reproduce, so a replacement would be a different
    /// engine wearing the same address (ADR 0101).
    #[test]
    fn a_dead_external_engine_is_released_where_our_own_is_respawned() {
        assert_eq!(
            decide_external(
                ProbeOutcome::Unreachable,
                false,
                established(),
                EXTERNAL_RELEASE_MISSES
            ),
            SuperviseAction::Release
        );
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                established(),
                DEAD_MISS_THRESHOLD,
                0
            ),
            SuperviseAction::Respawn,
            "our own engine still comes back"
        );
    }

    /// Releasing waits longer than a respawn does. An external launcher that
    /// writes no pidfile leaves a busy engine looking exited, and dropping the
    /// stack takes its route with it.
    #[test]
    fn a_short_silence_does_not_release_an_external_engine() {
        for misses in [1, DEAD_MISS_THRESHOLD, EXTERNAL_RELEASE_MISSES - 1] {
            assert_eq!(
                decide_external(ProbeOutcome::Unreachable, false, established(), misses),
                SuperviseAction::Wait,
                "misses={misses} is not yet evidence the engine is gone"
            );
        }
    }

    /// The never-cull rule covers both kinds alike. An external engine that is
    /// alive is left alone, however it is answering.
    #[test]
    fn an_alive_external_engine_is_never_released() {
        for outcome in [
            ProbeOutcome::Slow,
            ProbeOutcome::Unreachable,
            ProbeOutcome::Other,
        ] {
            for misses in [1, 5, 9999] {
                assert_eq!(
                    decide_external(outcome, true, established(), misses),
                    SuperviseAction::Wait,
                    "outcome={outcome:?} misses={misses}"
                );
            }
        }
    }

    #[test]
    fn restart_cap_marks_unhealthy_instead_of_respawning() {
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                established(),
                DEAD_MISS_THRESHOLD,
                RESTART_CAP
            ),
            SuperviseAction::MarkUnhealthy
        );
    }

    // ── Provisioning-failure retry policy ──────────────────────────────────
    // Pinned in both directions: a transient failure is retried, a terminal one
    // is not, and the retry is bounded and backed off. Without the first, a
    // gateway that autostarts before Docker Desktop has its daemon socket
    // latches every workspace dead for the gateway's lifetime.

    #[test]
    fn a_transient_provisioning_failure_is_retried() {
        assert_eq!(
            provision_failure_action(ProvisionErrorKind::Transient, 1),
            ProvisionFailureAction::Retry,
            "one Docker hiccup must not be a permanent verdict"
        );
    }

    #[test]
    fn a_terminal_provisioning_failure_latches_on_the_first_attempt() {
        // Same reasoning as a reported terminal boot failure (ADR 0014): the
        // retry re-runs the identical failure, so spending the budget first
        // only delays the message the user needs.
        assert_eq!(
            provision_failure_action(ProvisionErrorKind::Terminal, 1),
            ProvisionFailureAction::Latch
        );
    }

    #[test]
    fn provisioning_retries_are_bounded_by_the_restart_cap() {
        // Walk the loop the supervisor actually walks: attempt 1 is `bring_up`,
        // each later one a `respawn_stack`. It must stop, and stop at the budget.
        let mut attempts = 1;
        while provision_failure_action(ProvisionErrorKind::Transient, attempts)
            == ProvisionFailureAction::Retry
        {
            attempts += 1;
            assert!(
                attempts <= RESTART_CAP,
                "retry loop ran past the budget at attempt {attempts}"
            );
        }
        assert_eq!(
            attempts, RESTART_CAP,
            "the budget must be spent in full before latching"
        );
    }

    #[test]
    fn the_stack_a_transient_failure_leaves_behind_is_one_the_supervisor_respawns() {
        // `health: Unhealthy` makes `supervise_once` skip the stack before it
        // ever probes. `bring_up` leaves `Booting`, one attempt and no engine
        // process, so assert that shape reaches `Respawn` once the backoff and
        // the miss threshold pass.
        let attempts = 1;
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false, // no engine was spawned, so nothing is alive
                respawn_backoff(attempts) + Duration::from_secs(1),
                DEAD_MISS_THRESHOLD,
                attempts,
            ),
            SuperviseAction::Respawn
        );
    }

    #[test]
    fn a_retry_waits_out_its_backoff_before_running_docker_again() {
        // Provisioning shells out to `docker` several times per attempt, so the
        // gate has to hold even with misses piled up.
        let attempts = 3;
        assert_eq!(
            decide(
                ProbeOutcome::Unreachable,
                false,
                respawn_backoff(attempts) - Duration::from_secs(1),
                999,
                attempts,
            ),
            SuperviseAction::Wait
        );
    }

    #[test]
    fn respawn_backoff_grows_from_the_old_flat_gap_up_to_the_cap() {
        // The first gap is the flat one, so a one-off engine crash recovers
        // promptly.
        assert_eq!(respawn_backoff(0), RESPAWN_BACKOFF);
        // Then it doubles, and never shrinks or overflows however many attempts
        // are claimed.
        let mut previous = respawn_backoff(0);
        for attempts in 1..=64u32 {
            let gap = respawn_backoff(attempts);
            assert!(gap >= previous, "backoff shrank at attempt {attempts}");
            assert!(gap <= RESPAWN_BACKOFF_MAX, "backoff blew the cap");
            previous = gap;
        }
        assert_eq!(respawn_backoff(1), Duration::from_secs(10));
        assert_eq!(respawn_backoff(u32::MAX), RESPAWN_BACKOFF_MAX);
    }

    #[test]
    fn the_retry_budget_outlasts_a_cold_docker_desktop_start() {
        // Why the budget is spent over grown gaps: it has to still be trying
        // when Docker Desktop finishes starting. Sum the gaps the supervisor
        // will actually wait, from the first attempt onward.
        let window: Duration = (1..RESTART_CAP).map(respawn_backoff).sum();
        assert!(
            window >= Duration::from_secs(120),
            "retry window {window:?} is too short to outlast a Docker Desktop cold start"
        );
    }

    // ── Boot-failure disposition ───────────────────────────────────────────

    #[test]
    fn only_a_terminal_boot_failure_stops_the_supervisor() {
        // The retrying failure is the gateway narrating its own backoff.
        // Reading it as terminal would latch precisely the workspace it exists
        // to keep alive.
        let retrying = BootFailure::retrying("The Docker daemon is not running yet.", 2, 5);
        assert!(!retrying.is_terminal());
        assert_eq!(
            respawn_decision(
                ProbeOutcome::Unreachable,
                false,
                established(),
                DEAD_MISS_THRESHOLD,
                2,
                retrying.is_terminal(),
                EngineKeeper::Gateway,
            ),
            SuperviseAction::Respawn
        );
        assert!(BootFailure::terminal("A newer Lucidos migrated this database.").is_terminal());
    }

    #[test]
    fn a_retrying_failure_is_what_the_splash_says() {
        // A failure arm that clears the phase and sets nothing leaves the
        // splash on "Workspace starting…". The actual reason is then buried in
        // the picker's tooltip.
        let retrying = BootFailure::retrying("The Docker daemon is not running yet.", 2, 5);
        assert_eq!(
            splash_label(Some(&retrying), Some(BootPhase::ProvisioningDatabase)),
            "The Docker daemon is not running yet. Retrying… (attempt 2 of 5)",
            "the reason must outrank the phase it failed during"
        );
        // No failure: unchanged phase narration.
        assert_eq!(
            splash_label(None, Some(BootPhase::Migrating)),
            BootPhase::Migrating.label()
        );
        assert_eq!(splash_label(None, None), boot_phase::DEFAULT_LABEL);
        // A terminal failure is rendered by `failed_page`, never as an
        // auto-refreshing label.
        let terminal = BootFailure::terminal("A newer Lucidos migrated this database.");
        assert_eq!(
            splash_label(Some(&terminal), None),
            boot_phase::DEFAULT_LABEL
        );
    }

    // ── Re-keying an engine adopted with no stamp key (rekey_due) ──────────

    /// Invariant 8 of the unattested-callers plan: a keyless engine the gateway
    /// keeps is respawned for a key, but never while a turn may be running.
    #[test]
    fn only_an_idle_engine_the_gateway_may_respawn_is_respawned_for_the_stream() {
        assert!(stream_respawn_due(true, false, Some(true)));
        assert!(
            !stream_respawn_due(true, false, Some(false)),
            "a running turn would die"
        );
        assert!(
            !stream_respawn_due(true, false, None),
            "an unanswered question is not idle"
        );
        assert!(
            !stream_respawn_due(true, true, Some(true)),
            "it serves the stream"
        );
        assert!(
            !stream_respawn_due(false, false, Some(true)),
            "not the gateway's to replace, or already respawned once"
        );
    }

    #[test]
    fn only_an_idle_keyless_engine_is_rekeyed() {
        assert!(rekey_due(true, Some(true)));
        assert!(!rekey_due(true, Some(false)), "a running turn would die");
        assert!(!rekey_due(true, None), "an unanswered question is not idle");
        assert!(
            !rekey_due(false, Some(true)),
            "a keyed or external engine stays"
        );
    }

    // ── Probe staleness guard (probe_result_is_stale) ──────────────────────
    // The supervisor drops the stack lock across the probe, so on re-lock the
    // stack may have changed. These pin which results must be DISCARDED.

    #[test]
    fn removed_stack_result_is_stale() {
        // A concurrent stop or delete removed the stack from the map, so never
        // apply, whatever the generation.
        let t0 = Instant::now();
        assert!(probe_result_is_stale(
            false,
            Some(t0),
            Some(t0),
            Health::Booting
        ));
        assert!(probe_result_is_stale(false, None, None, Health::Healthy));
    }

    #[test]
    fn respawned_stack_result_is_stale() {
        // `last_spawn` moved during the probe, so the probe described the OLD
        // engine and applying it would bounce a just-restarted workspace.
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        assert!(probe_result_is_stale(
            true,
            Some(t0),
            Some(t1),
            Health::Booting
        ));
        // A re-adopted engine (None) that respawned during the probe (Some) too.
        assert!(probe_result_is_stale(true, None, Some(t1), Health::Booting));
    }

    #[test]
    fn capped_unhealthy_result_is_stale() {
        // Capped Unhealthy while the probe was in flight, so left for a manual
        // retry.
        let t0 = Instant::now();
        assert!(probe_result_is_stale(
            true,
            Some(t0),
            Some(t0),
            Health::Unhealthy
        ));
    }

    #[test]
    fn unchanged_present_result_applies() {
        // Still present, same generation, not capped: apply the probe result.
        let t0 = Instant::now();
        assert!(!probe_result_is_stale(
            true,
            Some(t0),
            Some(t0),
            Health::Healthy
        ));
        assert!(!probe_result_is_stale(
            true,
            Some(t0),
            Some(t0),
            Health::Booting
        ));
    }

    #[test]
    fn readopted_engine_unchanged_applies() {
        // A re-adopted engine keeps `last_spawn == None`, which counts as
        // unchanged, so its healthy probes still apply. Otherwise it never
        // leaves Booting.
        assert!(!probe_result_is_stale(true, None, None, Health::Booting));
        assert!(!probe_result_is_stale(true, None, None, Health::Healthy));
    }

    #[tokio::test]
    async fn an_unpaired_caller_cannot_start_a_stopped_workspace_with_an_app_asset() {
        // An app asset is exempt from the device gate, so this request arrives
        // with nobody behind it. `classify_navigation` reads `Accept` when
        // there is no fetch metadata, so a hand-written one can claim to be a
        // page load. Starting an engine on that would undo the picker's Stop
        // for a caller who never paired.
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "dev".into(),
                "Dev".into(),
                51999,
            ))
            .unwrap();

        let request = axum::extract::Request::builder()
            .method("GET")
            .uri("/dev/api/v1/sdk.js")
            .header(header::ACCEPT, "text/html")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = gateway_router(state.clone())
            .oneshot(request)
            .await
            .unwrap();

        // The same answer as an unknown workspace (`unauth_disclosure_tests`).
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(
            response.headers().get("x-lucidos-boot-splash").is_none(),
            "an exempt path must never answer with the starting page"
        );
        tokio::task::yield_now().await;
        assert!(state.inner.starting.lock().await.is_empty());
    }

    #[tokio::test]
    async fn an_unpaired_caller_cannot_start_a_stopped_workspace_with_a_frame_capability() {
        // The sibling of the app-asset case above, and the same hazard. A
        // capability path walks past the device gate, so a caller with one
        // could otherwise resurrect the engine the picker's Stop shut down.
        // Presence decides, not validity: a forged segment is no more a person
        // arriving than a signed one.
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .add(Workspace::gateway_provisioned(
                "dev".into(),
                "Dev".into(),
                51998,
            ))
            .unwrap();

        // A real pass, so the request clears the device gate and reaches the
        // branch under test. `for_tests_with_static_dir` mints this token.
        let key = lucidos_frame_capability::derive_key("test-local-token");
        let cap = lucidos_frame_capability::mint(
            &key,
            "dev",
            "site-publisher",
            chrono::Utc::now().timestamp(),
            lucidos_frame_capability::TTL_SECS,
        )
        .unwrap();

        let request = axum::extract::Request::builder()
            .method("GET")
            .uri(format!("/dev/~cap/{cap}/data/artifacts/web/x/index.html"))
            .header(header::ACCEPT, "text/html")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = gateway_router(state).oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            response.headers().get("x-lucidos-boot-splash").is_none(),
            "a capability path must answer 'stopped', never the starting page"
        );
    }

    // ── Adopting a directory that already exists ─────────────────────────────
    //
    // Driven through the real control router, so the route, the body shape and
    // the status code are all part of what is asserted. Each test owns its
    // tempdir, because the default scratch path is keyed by pid and shared by
    // every test in the binary. Two of these would race on the registry write.

    /// A state and a scratch root, both owned by one test.
    fn adopting_state() -> (GatewayState, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
        (state, dir)
    }

    #[tokio::test]
    async fn native_adoption_secures_auth_before_installing_routes_and_aborts_on_failure() {
        let (Some(bin), Some(lib)) = (
            std::env::var_os("LUCIDOS_PG_BIN_DIR"),
            std::env::var_os("LUCIDOS_PG_LIB_DIR"),
        ) else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
                "Native adoption regression needs LUCIDOS_PG_BIN_DIR and LUCIDOS_PG_LIB_DIR"
            ));
            return;
        };
        if !crate::private_child::in_private_child(
            module_path!(),
            "native_adoption_secures_auth_before_installing_routes_and_aborts_on_failure",
        ) {
            return;
        }
        struct Cluster {
            bin: PathBuf,
            lib: PathBuf,
            data: PathBuf,
        }
        impl Cluster {
            fn command(&self, tool: &str) -> std::process::Command {
                let mut command = std::process::Command::new(self.bin.join(tool));
                command
                    .env("DYLD_LIBRARY_PATH", &self.lib)
                    .env("LD_LIBRARY_PATH", &self.lib);
                command
            }
            fn ctl(&self, args: &[&str]) {
                let output = self
                    .command("pg_ctl")
                    .arg("-D")
                    .arg(&self.data)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        impl Drop for Cluster {
            fn drop(&mut self) {
                if self.data.join("postmaster.pid").exists() {
                    self.ctl(&["-m", "immediate", "-w", "stop"]);
                }
            }
        }
        for fail in [false, true] {
            let (mut state, root) = adopting_state();
            state.storage_mut().pg_backend = PgBackend::Embedded {
                bin: bin.clone().into(),
                lib: lib.clone().into(),
            };
            let dir = a_directory(root.path(), "native-adoption");
            let ws = adopted(&state, json!({ "dir": dir })).await;
            let data = postgres::embedded_data_dir(state.app_data());
            let cluster = Cluster {
                bin: bin.clone().into(),
                lib: lib.clone().into(),
                data,
            };
            let output = cluster
                .command("initdb")
                .arg("-D")
                .arg(&cluster.data)
                .args([
                    "-U",
                    "lucidos",
                    "--auth-local=trust",
                    "--auth-host=reject",
                    "--encoding=UTF8",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let socket =
                lucidos_engine_socket::owner_only_subdir("pg", &cluster.data, ".s.PGSQL.5432")
                    .unwrap();
            let options = format!(
                "-c listen_addresses='' -c unix_socket_directories='{}'",
                socket.display()
            );
            let log = cluster.data.join("server.log");
            cluster.ctl(&["-l", log.to_str().unwrap(), "-o", &options, "-w", "start"]);
            let pid = postgres::read_postmaster_pid(&cluster.data);
            if fail {
                std::fs::remove_file(cluster.data.join("pg_hba.conf")).unwrap();
                std::fs::create_dir(cluster.data.join("pg_hba.conf")).unwrap();
            }
            state.adopt_running_engine(ws.clone()).await;
            assert_eq!(postgres::read_postmaster_pid(&cluster.data), pid);
            assert!(state.inner.starting.lock().await.is_empty());
            assert_eq!(state.route(&ws.id).is_some(), !fail);
            assert_eq!(state.inner.stacks.lock().await.contains_key(&ws.id), !fail);
            if !fail {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let output = cluster
                            .command("psql")
                            .env("PGPASSFILE", "/dev/null")
                            .env_remove("PGPASSWORD")
                            .arg("-h")
                            .arg(&socket)
                            .args([
                                "-p", "5432", "-U", "lucidos", "-d", "postgres", "-w", "-c",
                                "SELECT 1",
                            ])
                            .output()
                            .unwrap();
                        if output.status.success() {
                            tokio::task::yield_now().await;
                            continue;
                        }
                        assert!(String::from_utf8_lossy(&output.stderr).contains("password"));
                        break;
                    }
                })
                .await
                .unwrap();
            }
        }
    }

    #[tokio::test]
    async fn cleanup_interrupted_delete_blocks_restart_after_state_reload() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "recoverable");
        let (ws, _) = state
            .adopt_workspace_with_cleanup(&dir, None, None, None, &Default::default(), false)
            .await
            .unwrap();
        let (mut entry, trash) = lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &ws,
            dir.clone(),
            |dump| {
                std::fs::write(dump, b"stub recovery dump")?;
                Ok(())
            },
        )
        .unwrap();
        entry.move_folder(&trash).unwrap();
        assert!(state.snapshot_restore_blocks(&ws.id));
        // No in-memory deletion marker exists. A newly constructed gateway sees
        // the same journal and must not provision an empty replacement.
        let reloaded = GatewayState::for_tests_with_static_dir(Some(root.path().to_owned()));
        *reloaded.inner.registry.lock().unwrap() =
            Registry::load(&state.inner.storage.registry_path).unwrap();
        assert!(reloaded.snapshot_restore_blocks(&ws.id));
        let statuses = reloaded.list_status().await;
        let status = statuses.iter().find(|status| status.id == ws.id).unwrap();
        assert!(status.health == Health::Unhealthy);
        assert_eq!(
            status.last_error.as_deref(),
            Some(snapshot_restore::CLEANUP_INTERRUPTED)
        );
        assert!(status.delete_interrupted);
        let response = serve_workspace(
            &reloaded,
            &ws.id,
            "/sample/",
            axum::extract::Request::builder()
                .uri("/sample/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["reason"],
            "workspace_cleanup_needs_attention"
        );
        assert!(!dir.exists());
        assert!(trash.join("workspace").is_dir());
    }

    #[tokio::test]
    async fn cleanup_direct_delete_refuses_manual_callers_without_side_effects() {
        use tower::ServiceExt as _;
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "protected");
        state
            .adopt_workspace_with_cleanup(
                &dir,
                Some("Protected"),
                None,
                None,
                &Default::default(),
                false,
            )
            .await
            .unwrap();
        std::fs::write(dir.join("keep"), "precious").unwrap();
        for (device, origin, confirm, expected) in [
            (false, false, Some("Protected"), StatusCode::FORBIDDEN),
            (true, true, Some("Protected"), StatusCode::FORBIDDEN),
            (true, false, None, StatusCode::FORBIDDEN),
            (true, false, Some("wrong"), StatusCode::FORBIDDEN),
            (true, false, Some("Protected"), StatusCode::FORBIDDEN),
        ] {
            let mut request = axum::extract::Request::builder()
                .method("DELETE")
                .uri("/workspaces/protected")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"confirm": confirm}).to_string(),
                ))
                .unwrap();
            if device {
                request.extensions_mut().insert(auth::AuthenticatedDevice {
                    id: "device".into(),
                    label: "Test".into(),
                });
            }
            if origin {
                request.headers_mut().insert(
                    auth::HEADER_AGENT_ORIGIN_TOKEN,
                    HeaderValue::from_static("subprocess"),
                );
            }
            let response = crate::control::router()
                .with_state(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            assert_eq!(
                std::fs::read_to_string(dir.join("keep")).unwrap(),
                "precious"
            );
            assert_eq!(registered(&state).len(), 1);
        }
    }

    #[tokio::test]
    async fn trash_recovery_cancels_prepared_without_database_work() {
        let (state, temp) = adopting_state();
        let dir = a_directory(temp.path(), "prepared");
        let (workspace, _) = state
            .adopt_workspace_with_cleanup(&dir, None, None, None, &Default::default(), false)
            .await
            .unwrap();
        let registry_before = std::fs::read(&state.inner.storage.registry_path).unwrap();
        assert!(lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &workspace,
            dir.clone(),
            |dump| {
                std::fs::write(dump, "partial dump")?;
                Err("injected failure".into())
            },
        )
        .is_err());
        let root = std::fs::read_dir(state.app_data().join("deleted"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let id = root.file_name().unwrap().to_str().unwrap();
        assert!(state.snapshot_restore_blocks(&workspace.id));
        state
            .restore_trash_with(id, |_, _| {
                panic!("must never touch database during cancellation")
            })
            .await
            .unwrap();
        assert!(dir.exists());
        assert!(!state.snapshot_restore_blocks(&workspace.id));
        assert_eq!(
            std::fs::read(&state.inner.storage.registry_path).unwrap(),
            registry_before
        );
        assert_eq!(
            std::fs::read_to_string(root.join("database.dump")).unwrap(),
            "partial dump"
        );
    }

    #[tokio::test]
    async fn trash_recovery_retries_after_database_failure_and_folder_publication() {
        trash_recovery_with_phase(lucidos_gateway_storage::trash::Phase::Completed).await;
        trash_recovery_with_phase(lucidos_gateway_storage::trash::Phase::DatabaseDropped).await;
    }

    #[tokio::test]
    async fn trash_recovery_reconciles_moved_with_original_registration() {
        trash_recovery_with_phase(lucidos_gateway_storage::trash::Phase::Moved).await;
    }

    #[tokio::test]
    async fn owner_delete_refuses_peer_resources_before_any_effect() {
        for same_database in [false, true] {
            let (state, temp) = adopting_state();
            let dir = a_directory(temp.path(), "owned");
            let mut workspace =
                Workspace::gateway_provisioned("owned".into(), "Owned".into(), 9100);
            workspace.dir = dir.to_string_lossy().into_owned();
            let mut other = Workspace::gateway_provisioned(
                if same_database { "owned" } else { "other" }.into(),
                "Other".into(),
                9200,
            );
            other.dir = if same_database {
                a_directory(temp.path(), "other")
                    .to_string_lossy()
                    .into_owned()
            } else {
                temp.path().to_string_lossy().into_owned()
            };
            let peer = temp.path().join("peer/config");
            std::fs::create_dir_all(&peer).unwrap();
            let peer_path = peer.join("workspaces.json");
            let mut registry = Registry::default();
            registry.add(other).unwrap();
            registry.save(&peer_path).unwrap();
            let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
                state.app_data(),
                "owned",
                lucidos_gateway_base::cleanup_audit::Actor::Owner {
                    workspace_id: "owned".into(),
                },
            )
            .unwrap();
            let error = state
                .delete_confirmed_workspace_with_peers(&workspace, &audit, &[peer_path])
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(if same_database {
                "database is registered"
            } else {
                "overlaps"
            }));
            assert!(dir.exists());
            assert!(!state.app_data().join("deleted").exists());
        }
    }

    #[tokio::test]
    async fn registered_restore_refuses_another_registration_before_database_work() {
        for same_database in [false, true] {
            let (state, temp) = adopting_state();
            let dir = a_directory(temp.path(), "recovered");
            let mut workspace =
                Workspace::gateway_provisioned("recovered".into(), "Recovered".into(), 9100);
            workspace.dir = dir.to_string_lossy().into_owned();
            let (mut entry, root) = lucidos_gateway_storage::trash::Entry::prepare(
                &state.app_data().join("deleted"),
                &workspace,
                dir.clone(),
                |dump| {
                    std::fs::write(dump, "injected database")?;
                    Ok(())
                },
            )
            .unwrap();
            entry.move_folder(&root).unwrap();
            entry.phase = lucidos_gateway_storage::trash::Phase::Completed;
            entry.save(&root).unwrap();
            let mut other = Workspace::gateway_provisioned(
                if same_database { "recovered" } else { "other" }.into(),
                "Other".into(),
                9200,
            );
            other.dir = if same_database {
                a_directory(temp.path(), "other")
                    .to_string_lossy()
                    .into_owned()
            } else {
                temp.path().to_string_lossy().into_owned()
            };
            // Model another install, which may independently reuse the slug.
            let peer = temp.path().join("peer/config");
            std::fs::create_dir_all(&peer).unwrap();
            let peer_path = peer.join("workspaces.json");
            let mut registry = Registry::default();
            registry.add(other).unwrap();
            registry.save(&peer_path).unwrap();
            let id = root.file_name().unwrap().to_str().unwrap();
            assert!(state
                .restore_trash_with_peers(id, &[peer_path], |_, _| {
                    panic!("peer registration must refuse before database restore")
                })
                .await
                .is_err());
            assert!(!dir.exists());
        }
    }

    async fn trash_recovery_with_phase(phase: lucidos_gateway_storage::trash::Phase) {
        let (state, temp) = adopting_state();
        let dir = a_directory(temp.path(), "recovered");
        state
            .adopt_workspace_with_cleanup(
                &dir,
                Some("Recovered"),
                None,
                None,
                &Default::default(),
                false,
            )
            .await
            .unwrap();
        let workspace = state
            .inner
            .registry
            .lock()
            .unwrap()
            .get("recovered")
            .unwrap()
            .clone();
        let (mut entry, root) = lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &workspace,
            dir.clone(),
            |dump| {
                std::fs::write(dump, "injected database")?;
                Ok(())
            },
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = phase;
        entry.save(&root).unwrap();
        if entry.phase == lucidos_gateway_storage::trash::Phase::Completed {
            let mut registry = state.inner.registry.lock().unwrap();
            registry.remove("recovered").unwrap();
            registry.save(&state.inner.storage.registry_path).unwrap();
        }
        let id = root.file_name().unwrap().to_str().unwrap();
        assert!(state
            .restore_trash_with(id, |_, _| Err("injected restore failure".into()))
            .await
            .is_err());
        assert!(!dir.exists());
        assert!(state.snapshot_restore_blocks("recovered"));
        let operation =
            lucidos_gateway_storage::trash::Entry::load(&state.app_data().join("deleted"), id)
                .unwrap()
                .0
                .recovery
                .unwrap()
                .operation;
        let crash_root = root.clone();
        assert!(state
            .restore_trash_with(id, move |entry, _| {
                entry.clone().recover_folder(&crash_root)?;
                Err("injected crash after folder publication".into())
            })
            .await
            .is_err());
        assert!(dir.exists());
        state
            .restore_trash_with(id, move |entry, dump| {
                assert_eq!(entry.recovery.as_ref().unwrap().operation, operation);
                assert_eq!(std::fs::read_to_string(dump)?, "injected database");
                Ok(())
            })
            .await
            .unwrap();
        assert!(!state.snapshot_restore_blocks("recovered"));
        assert_eq!(
            Registry::load(&state.inner.storage.registry_path)
                .unwrap()
                .get("recovered"),
            Some(&workspace)
        );
        assert!(root.join("database.dump").exists());
        assert_eq!(
            lucidos_gateway_storage::trash::Entry::load(&state.app_data().join("deleted"), id)
                .unwrap()
                .0
                .phase,
            lucidos_gateway_storage::trash::Phase::Restored
        );
    }

    #[tokio::test]
    async fn trash_listing_route_preserves_legacy_entries() {
        use tower::ServiceExt as _;
        let (state, _root) = adopting_state();
        let legacy = state.app_data().join("deleted/legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("keep"), "recovery data").unwrap();
        let response = crate::control::router()
            .with_state(state)
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/trash")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let rows: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rows[0]["id"], "legacy");
        assert_eq!(rows[0]["status"], "legacy");
        assert!(rows[0]["bytes"].is_number());
        assert_eq!(
            std::fs::read_to_string(legacy.join("keep")).unwrap(),
            "recovery data"
        );
    }

    #[tokio::test]
    async fn cleanup_review_mutation_clears_cached_resources_and_suppresses_scans() {
        let (state, _) = adopting_state();
        {
            let mut cache = state.inner.storage.cleanup_review.lock().unwrap();
            cache.report.scanned_at = Some(chrono::Utc::now());
            cache.report.warnings.push("old resource".into());
        }
        let first = state.cleanup_review_mutation();
        let second = state.cleanup_review_mutation();
        let review = state.cleanup_review();
        assert!(review.refreshing);
        assert!(review.scanned_at.is_none());
        assert!(review.warnings.is_empty());
        assert!(!state.inner.storage.cleanup_review.lock().unwrap().running);
        drop(first);
        assert!(state.cleanup_review().refreshing);
        drop(second);
        let cache = state.inner.storage.cleanup_review.lock().unwrap();
        assert_eq!(cache.mutations, 0);
        assert!(cache.report.scanned_at.is_none());
    }

    #[tokio::test]
    async fn cleanup_review_route_reads_the_cached_observation_without_mutating_workspace() {
        use tower::ServiceExt as _;
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "sample");
        let (ws, _) = state
            .adopt_workspace_with_cleanup(&dir, None, None, None, &Default::default(), false)
            .await
            .unwrap();
        let before = std::fs::read(&state.inner.storage.registry_path).unwrap();
        let report = lucidos_gateway_storage::cleanup::scan(vec![ws], state.app_data(), Ok(vec![]));
        state.inner.storage.cleanup_review.lock().unwrap().report = report;
        let response = crate::control::router()
            .with_state(state.clone())
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/cleanup")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let review: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(review["rows"][0]["workspace"]["id"], "sample");
        assert_eq!(review["refreshing"], false);
        assert_eq!(
            std::fs::read(&state.inner.storage.registry_path).unwrap(),
            before
        );
        assert!(dir.exists());
    }

    #[tokio::test]
    async fn cleanup_registration_scopes_owner_and_local_cannot_downgrade() {
        let (state, root) = adopting_state();
        let a = a_directory(root.path(), "harness-a");
        let b = a_directory(root.path(), "harness-b");
        let spec = registry::CleanupRegistration {
            origin: Some(registry::WorkspaceOrigin::Eval),
            ephemeral: Some(true),
            expires_at: None,
        };
        let (wa, token) = state
            .adopt_workspace_with_cleanup(&a, None, None, None, &spec, false)
            .await
            .unwrap();
        let token = token.unwrap();
        let (wb, _) = state
            .adopt_workspace_with_cleanup(&b, None, None, None, &spec, false)
            .await
            .unwrap();
        // Prove the matching token passes authority without executing deletion.
        state
            .inner
            .snapshot_restores
            .lock()
            .unwrap()
            .insert(wa.id.clone());
        let response = state
            .delete_workspace_authorized(&wa.id, Some(&wa.name), Some(&token))
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
            "workspace_restoring"
        );
        state.inner.snapshot_restores.lock().unwrap().remove(&wa.id);
        assert!(wa.cleanup.permits_owner(&token));
        assert!(!wb.cleanup.permits_owner(&token));
        let before = registered(&state);
        assert!(state
            .adopt_workspace_with_cleanup(&a, None, None, None, &spec, false)
            .await
            .is_err());
        assert_eq!(registered(&state), before);
        let protect = registry::CleanupRegistration {
            origin: Some(registry::WorkspaceOrigin::User),
            ..Default::default()
        };
        let (raised, new_token) = state
            .adopt_workspace_with_cleanup(&a, None, None, None, &protect, false)
            .await
            .unwrap();
        assert!(new_token.is_none());
        assert!(!raised.cleanup.permits_owner(&token));
        assert!(!raised.cleanup.ephemeral);
        assert!(raised.cleanup.owner_token_digest.is_none());
        let response = state
            .delete_workspace_authorized(&wa.id, Some(&wa.name), Some(&token))
            .await;
        assert_eq!(
            response.unwrap_err().into_response().status(),
            StatusCode::FORBIDDEN
        );
        assert!(a.exists());
        assert!(b.exists());
        assert_eq!(registered(&state).len(), 2);
    }

    #[tokio::test]
    async fn navigation_activity_never_waits_for_a_lifecycle_operation() {
        let (state, _root) = adopting_state();
        let _operation = state.workspace_operation("busy").await;
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            state.record_workspace_navigation("busy"),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn interrupted_cleanup_navigation_preserves_registration_identity() {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let source = state.app_data().join("sample");
        std::fs::create_dir_all(&source).unwrap();
        let mut ws = Workspace::gateway_provisioned("sample".into(), "Sample".into(), 9100);
        ws.dir = source.to_string_lossy().into_owned();
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .workspaces
            .push(ws.clone());
        let (mut entry, root) = lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &ws,
            source,
            |_| Ok(()),
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        state.record_workspace_navigation("sample").await.unwrap();
        assert_eq!(
            state.inner.registry.lock().unwrap().get("sample"),
            Some(&ws)
        );
        assert!(lucidos_gateway_storage::trash::Entry::find_workspace(
            &state.app_data().join("deleted"),
            &ws
        )
        .unwrap()
        .is_some());
    }

    #[test]
    fn workspace_opens_are_durable_throttled_and_never_invent_registrations() {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let ws = Workspace::gateway_provisioned("sample".into(), "Sample".into(), 9100);
        state.inner.registry.lock().unwrap().workspaces.push(ws);
        let now = chrono::Utc::now();
        state.record_workspace_open("sample", now).unwrap();
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(
            saved.get("sample").unwrap().cleanup.last_opened_at,
            Some(now)
        );
        state
            .record_workspace_open("sample", now + chrono::Duration::seconds(5))
            .unwrap();
        assert_eq!(
            state
                .inner
                .registry
                .lock()
                .unwrap()
                .get("sample")
                .unwrap()
                .cleanup
                .last_opened_at,
            Some(now)
        );
        let later = now + chrono::Duration::minutes(2);
        state.record_workspace_open("sample", later).unwrap();
        assert_eq!(
            Registry::load(&state.inner.storage.registry_path)
                .unwrap()
                .get("sample")
                .unwrap()
                .cleanup
                .last_opened_at,
            Some(later)
        );
        state.record_workspace_open("absent", later).unwrap();
        assert_eq!(state.inner.registry.lock().unwrap().workspaces.len(), 1);
    }

    #[tokio::test]
    async fn only_paired_document_navigation_records_a_workspace_open() {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .workspaces
            .push(Workspace::gateway_provisioned(
                "sample".into(),
                "Sample".into(),
                9100,
            ));
        // The manifest route returns without starting an engine, while the
        // navigation classifier still exercises the paired-document policy.
        for (device, navigation) in [(false, true), (true, false), (true, true)] {
            let mut request = axum::http::Request::builder().uri("/sample/manifest.json");
            if navigation {
                request = request
                    .header("sec-fetch-dest", "document")
                    .header("sec-fetch-mode", "navigate");
            }
            let mut request = request.body(Body::empty()).unwrap();
            if device {
                request.extensions_mut().insert(auth::AuthenticatedDevice {
                    id: "test".into(),
                    label: "Test device".into(),
                });
            }
            let _ = serve_workspace(&state, "sample", "/sample/", request).await;
            assert_eq!(
                state
                    .inner
                    .registry
                    .lock()
                    .unwrap()
                    .get("sample")
                    .unwrap()
                    .cleanup
                    .last_opened_at
                    .is_some(),
                device && navigation
            );
        }
    }

    /// An existing workspace directory named `name`, under `root`.
    fn a_directory(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn registered(state: &GatewayState) -> Vec<Workspace> {
        state.inner.registry.lock().unwrap().workspaces.clone()
    }

    /// POST the adopt endpoint, answering with its status and parsed body.
    async fn adopt(state: &GatewayState, body: Value) -> (StatusCode, Value) {
        use tower::ServiceExt as _;
        let router = crate::control::router().with_state(state.clone());
        let request = axum::extract::Request::builder()
            .method("POST")
            .uri("/workspaces/adopt")
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The adopted entry, or a panic naming the refusal.
    async fn adopted(state: &GatewayState, body: Value) -> Workspace {
        let (status, body) = adopt(state, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body["workspace"].clone()).unwrap()
    }

    #[tokio::test]
    async fn adopting_a_directory_registers_it_and_starts_nothing() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");

        let ws = adopted(&state, json!({ "dir": arm })).await;

        assert_eq!(ws.id, "eval-lean-1", "the basename is the address");
        assert_eq!(ws.name, "eval-lean-1", "no name given, so the directory's");
        assert_eq!(ws.dir, arm.to_string_lossy());
        assert!(ws.port > 0, "the caller boots on this port");
        assert!(ws.database_url.is_none(), "the shared cluster derives it");
        // Registration only. Spawning an engine creates `.lucidos/` in the
        // adopted directory, for its state and its owner lock.
        assert!(state.inner.stacks.lock().await.is_empty());
        assert!(!arm.join(".lucidos").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_adopted_directory_becomes_a_storage_root() {
        use std::os::unix::fs::PermissionsExt as _;
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        std::fs::set_permissions(&arm, std::fs::Permissions::from_mode(0o755)).unwrap();

        adopted(&state, json!({ "dir": arm })).await;

        let mode = std::fs::metadata(&arm).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, lucidos_home::STORAGE_ROOT_MODE);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_adopt_leaves_the_directory_mode_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let (state, root) = adopting_state();
        let here = a_directory(&a_directory(root.path(), "here"), "eval-lean-1");
        let elsewhere = a_directory(&a_directory(root.path(), "elsewhere"), "eval-lean-1");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        adopted(&state, json!({ "dir": here })).await;

        let (status, _) = adopt(&state, json!({ "dir": elsewhere })).await;

        assert_eq!(status, StatusCode::CONFLICT);
        let mode = std::fs::metadata(&elsewhere).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    #[tokio::test]
    async fn an_adopted_workspace_does_not_run_in_the_background() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");

        let ws = adopted(&state, json!({ "dir": arm })).await;
        assert!(
            !ws.autostart,
            "an adopted directory is somebody else's, so the gateway does not \
             spawn an engine for it on every boot",
        );

        let other = a_directory(root.path(), "eval-control-1");
        let ws = adopted(&state, json!({ "dir": other, "autostart": true })).await;
        assert!(ws.autostart, "and an explicit true is honoured");
    }

    #[tokio::test]
    async fn the_entry_is_listed_by_the_running_gateway_and_survives_a_reload() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;

        // In memory, which is what makes it routable with no gateway restart.
        // Writing `workspaces.json` behind a running gateway does not, because
        // the registry it serves from is the one held here.
        let listed = state.list_status().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "eval-lean-1");
        assert_eq!(listed[0].port, ws.port);

        // And on disk, so a later gateway boot finds it too.
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(saved.get("eval-lean-1"), Some(&ws));
    }

    #[tokio::test]
    async fn re_adopting_the_same_path_keeps_the_port_and_the_user_set_name() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let first = adopted(&state, json!({ "dir": arm })).await;

        // The picker's two controls, both user-set.
        state
            .rename_workspace("eval-lean-1", "Lean arm, repeat 1")
            .await
            .unwrap();
        state.set_autostart("eval-lean-1", true).await.unwrap();

        let again = adopted(&state, json!({ "dir": arm })).await;
        assert_eq!(again.port, first.port, "a moved port strands the engine");
        assert_eq!(again.name, "Lean arm, repeat 1");
        assert!(
            again.autostart,
            "the picker toggle is not undone by a re-seed"
        );
        assert_eq!(registered(&state).len(), 1, "updated, never duplicated");
    }

    #[tokio::test]
    async fn re_adopting_with_a_name_sets_it() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        adopted(&state, json!({ "dir": arm })).await;

        let named = json!({ "dir": arm, "name": "Lean arm, repeat 1" });
        assert_eq!(
            adopted(&state, named.clone()).await.name,
            "Lean arm, repeat 1"
        );
        // Its own name is not a collision with itself.
        assert_eq!(adopted(&state, named).await.name, "Lean arm, repeat 1");
    }

    /// The dev launcher allocates a workspace's port itself, so it adopts with
    /// that port rather than taking one the registry picks.
    #[tokio::test]
    async fn adopting_with_a_port_registers_that_port() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");

        let ws = adopted(&state, json!({ "dir": dir, "port": 45173 })).await;

        assert_eq!(ws.port, 45173);
        assert!(!ws.autostart, "a launcher's workspace starts when launched");
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(saved.get("dev").unwrap().port, 45173);
    }

    /// A fresh gateway spawning a stopped dev workspace still registered on
    /// its pre-ADR-0821 port moves it first. Spawning on the old port made the
    /// launcher's adopt on the new one a 409.
    #[tokio::test]
    async fn a_spawn_moves_a_stopped_workspace_off_its_legacy_dev_port() {
        use lucidos_gateway_constants::{
            translate_legacy_dev_engine_port, DEV_ENGINE_PORT_WALK_LIMIT,
            DEV_LEGACY_ENGINE_PORT_BASE,
        };
        // A dev workspace on this machine may hold any one of the new ports.
        let (legacy, free) = (0..DEV_ENGINE_PORT_WALK_LIMIT)
            .map(|offset| DEV_LEGACY_ENGINE_PORT_BASE + offset)
            .filter_map(|old| Some((old, translate_legacy_dev_engine_port(old)?)))
            .find(|(_, new)| {
                let target = SocketAddr::from((Ipv4Addr::LOCALHOST, *new));
                lucidos_loopback_listener::bind(&[target]).is_ok()
            })
            .expect("a free dev engine port");
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        let ws = adopted(&state, json!({ "dir": dir, "port": legacy })).await;

        let moved = state.move_off_legacy_dev_port(ws).await;

        assert_eq!(moved.port, free);
        assert_eq!(registered(&state)[0].port, free);
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(saved.get("dev").unwrap().port, free);
    }

    #[tokio::test]
    async fn a_spawn_keeps_a_port_outside_the_legacy_range() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        let ws = adopted(&state, json!({ "dir": dir, "port": 45173 })).await;

        assert_eq!(state.move_off_legacy_dev_port(ws).await.port, 45173);
    }

    #[tokio::test]
    async fn a_packaged_gateway_never_moves_a_port() {
        let root = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()))
            .packaged_for_tests();
        let dir = a_directory(root.path(), "dev");
        let ws = adopted(&state, json!({ "dir": dir, "port": 5173 })).await;

        assert_eq!(state.move_off_legacy_dev_port(ws).await.port, 5173);
    }

    /// Two entries must never share a port, so a target another workspace
    /// holds leaves this one where it is.
    #[tokio::test]
    async fn a_spawn_keeps_its_legacy_port_when_the_new_one_is_taken() {
        let (state, root) = adopting_state();
        let holder = a_directory(root.path(), "other");
        adopted(&state, json!({ "dir": holder, "port": 17173 })).await;
        let dir = a_directory(root.path(), "dev");
        let ws = adopted(&state, json!({ "dir": dir, "port": 5173 })).await;

        assert_eq!(state.move_off_legacy_dev_port(ws).await.port, 5173);
        let saved = Registry::load(&state.inner.storage.registry_path).unwrap();
        assert_eq!(saved.get("dev").unwrap().port, 5173);
    }

    /// The launcher's adopt can move the entry after a boot pass read it.
    /// The spawn then follows the registry and never writes the stale port.
    #[tokio::test]
    async fn a_spawn_follows_a_port_the_launcher_moved_meanwhile() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        let stale = adopted(&state, json!({ "dir": dir, "port": 5175 })).await;
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .get_mut("dev")
            .unwrap()
            .port = 17180;

        assert_eq!(state.move_off_legacy_dev_port(stale).await.port, 17180);
        assert_eq!(registered(&state)[0].port, 17180);
    }

    /// Something outside the registry may hold the new port. The engine
    /// could not bind it, so the workspace keeps its old port.
    #[tokio::test]
    async fn a_spawn_keeps_its_legacy_port_when_another_program_holds_the_new_one() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        let legacy = lucidos_gateway_constants::DEV_LEGACY_ENGINE_PORT_BASE + 998;
        let target = lucidos_gateway_constants::translate_legacy_dev_engine_port(legacy).unwrap();
        // Held here, or by another program already: either way it is taken.
        let _held =
            lucidos_loopback_listener::bind(&[SocketAddr::from((Ipv4Addr::LOCALHOST, target))]);
        let ws = adopted(&state, json!({ "dir": dir, "port": legacy })).await;

        assert_eq!(state.move_off_legacy_dev_port(ws).await.port, legacy);
    }

    /// A relaunch on a new port moves a stopped workspace there, and keeps
    /// what the picker set.
    #[tokio::test]
    async fn re_adopting_a_stopped_workspace_with_a_new_port_moves_it() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        adopted(&state, json!({ "dir": dir, "port": 45173 })).await;
        state.rename_workspace("dev", "Dev box").await.unwrap();
        state.set_autostart("dev", true).await.unwrap();

        let moved = adopted(&state, json!({ "dir": dir, "port": 45174 })).await;

        assert_eq!(moved.port, 45174);
        assert_eq!(moved.name, "Dev box");
        assert!(moved.autostart);
    }

    #[tokio::test]
    async fn adopting_a_port_another_workspace_holds_is_refused() {
        let (state, root) = adopting_state();
        let first = a_directory(root.path(), "dev");
        let second = a_directory(root.path(), "myws");
        adopted(&state, json!({ "dir": first, "port": 45173 })).await;

        let (status, body) = adopt(&state, json!({ "dir": second, "port": 45173 })).await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("'dev'"), "{body}");
        assert_eq!(registered(&state).len(), 1);
    }

    #[tokio::test]
    async fn adopting_port_zero_is_refused() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "dev");
        let (status, body) = adopt(&state, json!({ "dir": dir, "port": 0 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(registered(&state).is_empty());
    }

    /// Moving the port under a running engine would strand it: the gateway
    /// would route to a port nothing serves.
    #[tokio::test]
    async fn moving_the_port_of_a_running_workspace_is_refused() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": dir })).await;
        let _engine = StubEngine::serving(&state, &ws, minutes_ago(5));
        state.adopt_running_engines().await;
        let routed = Some(state.engine_address_of(&ws));
        assert_eq!(state.route("eval-lean-1"), routed);

        let other = ws.port.checked_add(1).unwrap_or(ws.port - 1);
        let (status, body) = adopt(&state, json!({ "dir": dir, "port": other })).await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(registered(&state)[0].port, ws.port);
        assert_eq!(state.route("eval-lean-1"), routed);
        // The same port is not a move.
        adopted(&state, json!({ "dir": dir, "port": ws.port })).await;
    }

    /// The launcher used to rewrite `workspaces.json` behind a running gateway,
    /// and a stop re-read the file. A truncated file read as an empty registry,
    /// so the stop answered 404 and the gateway forgot every workspace.
    #[tokio::test]
    async fn a_stop_never_rereads_the_registry_file() {
        let (state, root) = adopting_state();
        let dir = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": dir })).await;
        std::fs::write(&state.inner.storage.registry_path, "").unwrap();

        assert_eq!(stop_call(&state, "eval-lean-1").await, StatusCode::ACCEPTED);
        assert_eq!(registered(&state), vec![ws]);
    }

    #[tokio::test]
    async fn a_same_slug_adopt_of_another_directory_is_refused() {
        let (state, root) = adopting_state();
        let here = a_directory(&a_directory(root.path(), "here"), "eval-lean-1");
        let elsewhere = a_directory(&a_directory(root.path(), "elsewhere"), "eval-lean-1");
        let first = adopted(&state, json!({ "dir": here })).await;

        let (status, body) = adopt(&state, json!({ "dir": elsewhere })).await;
        assert_eq!(status, StatusCode::CONFLICT);
        // Both paths, because the caller cannot fix this without knowing which
        // other tree holds the address.
        let message = body["error"].as_str().unwrap();
        assert!(message.contains(&here.display().to_string()), "{message}");
        assert!(
            message.contains(&elsewhere.display().to_string()),
            "{message}"
        );
        assert!(
            message.contains("Rename one of the directories"),
            "{message}"
        );
        assert!(message.contains("delete that workspace"), "{message}");
        assert_eq!(
            registered(&state),
            vec![first],
            "a repoint would orphan the first workspace's data",
        );
    }

    #[tokio::test]
    async fn a_path_that_cannot_be_adopted_is_refused_before_anything_is_written() {
        let (state, root) = adopting_state();
        let file = root.path().join("eval-lean-1");
        std::fs::write(&file, b"not a directory").unwrap();
        // 65 characters, one past the id length limit. This is the only way
        // `slugify` produces something `is_valid_id` rejects: it lowercases,
        // collapses punctuation and trims dashes, but it never truncates.
        let too_long = a_directory(root.path(), &"e".repeat(65));

        for (path, expected) in [
            (PathBuf::from("eval-lean-1"), "not an absolute path"),
            (root.path().join("eval-nothing-here"), "cannot read"),
            (file, "not a directory"),
            (too_long, "does not name a workspace address"),
        ] {
            let (status, body) = adopt(&state, json!({ "dir": path })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path:?}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains(expected),
                "{path:?}: {body}"
            );
        }
        assert!(registered(&state).is_empty());
    }

    #[tokio::test]
    async fn a_display_name_another_workspace_carries_is_refused() {
        let (state, root) = adopting_state();
        let first = a_directory(root.path(), "eval-lean-1");
        adopted(&state, json!({ "dir": first, "name": "Lean arm" })).await;

        let second = a_directory(root.path(), "eval-control-1");
        let (status, body) = adopt(&state, json!({ "dir": second, "name": "  LEAN ARM  " })).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["error"].as_str().unwrap(),
            name_taken_message("Lean arm"),
            "the same sentence create gives, quoting the name as stored",
        );
        assert_eq!(registered(&state).len(), 1);
    }

    #[tokio::test]
    async fn create_refuses_a_name_whose_database_postgres_would_truncate() {
        let (state, _root) = adopting_state();
        let name = "w".repeat(lucidos_gateway_storage::postgres::MAX_NEW_WORKSPACE_ID_BYTES + 1);

        let Err(refusal) = state.create_workspace(&name).await else {
            panic!("a {}-byte workspace id was minted", name.len());
        };
        let response = axum::response::IntoResponse::into_response(refusal);

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(registered(&state).is_empty());
    }

    #[tokio::test]
    async fn a_first_adopt_refuses_a_basename_whose_database_postgres_would_truncate() {
        let (state, root) = adopting_state();
        let too_long =
            "a".repeat(lucidos_gateway_storage::postgres::MAX_NEW_WORKSPACE_ID_BYTES + 1);
        let dir = a_directory(root.path(), &too_long);

        let (status, body) = adopt(&state, json!({ "dir": dir })).await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(registered(&state).is_empty());
    }

    #[test]
    fn the_truncation_check_measures_the_suffixed_address() {
        let limit = lucidos_gateway_storage::postgres::MAX_NEW_WORKSPACE_ID_BYTES;
        let at_limit = "a".repeat(limit);
        assert!(refuse_an_id_postgres_would_truncate("x", &at_limit).is_ok());

        // A name at the limit whose address took a suffix is measured with it.
        let suffixed = format!("{at_limit}-2");
        let refusal = refuse_an_id_postgres_would_truncate(&at_limit, &suffixed).unwrap_err();
        let body = axum::response::IntoResponse::into_response(refusal);
        assert_eq!(body.status(), StatusCode::BAD_REQUEST);
    }

    // ── Adopting an engine the gateway did not start ─────────────────────────
    //
    // What makes an adopted workspace a real one. Its caller boots an engine on
    // the port the registry handed back, and the supervise tick picks that
    // engine up. Before this, the entry read "not started" for the whole life of
    // the gateway, because only a restart or a document navigation installed a
    // stack.

    fn minutes_ago(minutes: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() - chrono::Duration::minutes(minutes)
    }

    /// A stand-in engine on a workspace's engine socket, answering
    /// `/api/v1/health` until the test drops it. It names the workspace it
    /// serves, which is how the gateway knows it is that workspace's engine. It
    /// reports a start time, which is how the gateway tells a fresh engine from
    /// one a stop is still draining.
    struct StubEngine {
        started_at: Arc<Mutex<chrono::DateTime<chrono::Utc>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl StubEngine {
        /// A stand-in engine whose health body names `ws`'s directory.
        fn serving(
            state: &GatewayState,
            ws: &Workspace,
            started_at: chrono::DateTime<chrono::Utc>,
        ) -> StubEngine {
            let dir = ws.resolve_dir(state.app_data());
            StubEngine::naming(state, ws, &dir, started_at)
        }

        /// A stand-in on `ws`'s engine socket whose health body names `named`.
        fn naming(
            state: &GatewayState,
            ws: &Workspace,
            named: &Path,
            started_at: chrono::DateTime<chrono::Utc>,
        ) -> StubEngine {
            let workspace = named.to_string_lossy().into_owned();
            let listener = lucidos_gateway_base::engine_hop::test_engine::bind_for_workspace(
                &ws.resolve_dir(state.app_data()),
            );
            let started_at = Arc::new(Mutex::new(started_at));
            let reported = Arc::clone(&started_at);
            let task = tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                while let Ok((mut sock, _)) = listener.accept().await {
                    let body = serde_json::json!({
                        "status": "ok",
                        "workspace_path": workspace,
                        "started_at": reported.lock().unwrap().to_rfc3339(),
                    })
                    .to_string();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = sock.read(&mut buf).await;
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(body.as_bytes()).await;
                        let _ = sock.flush().await;
                    });
                }
            });
            StubEngine { started_at, task }
        }

        /// A DIFFERENT engine takes the workspace over, which is what the eval
        /// harness does after it releases an arm.
        fn relaunched(&self) {
            *self.started_at.lock().unwrap() = chrono::Utc::now() + chrono::Duration::seconds(1);
        }
    }

    impl Drop for StubEngine {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn one_status(state: &GatewayState) -> WorkspaceStatus {
        let mut all = state.list_status().await;
        assert_eq!(all.len(), 1, "these tests register exactly one workspace");
        all.remove(0)
    }

    /// The reported defect, end to end: adopt a directory, boot an engine on the
    /// port that came back, and the picker must stop calling it "not started".
    #[tokio::test]
    async fn an_adopted_workspace_whose_engine_answers_is_healthy_without_being_opened() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let _engine = StubEngine::serving(&state, &ws, minutes_ago(5));

        state.adopt_running_engines().await;

        let status = one_status(&state).await;
        assert_eq!(
            status.health,
            Health::Healthy,
            "its engine is answering on the port the registry handed out"
        );
        assert_eq!(status.last_error, None, "nothing failed here");
        assert_eq!(
            state.route("eval-lean-1"),
            Some(state.engine_address_of(&ws)),
            "and it is proxied, not merely badged"
        );
    }

    /// Whatever answers health on a workspace's engine socket is not that
    /// workspace's engine until it says so. Adopting a stranger would proxy this
    /// workspace's traffic, with the local token, to another workspace.
    #[tokio::test]
    async fn an_engine_serving_another_workspace_is_not_adopted() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let stranger = a_directory(root.path(), "eval-control-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let _engine = StubEngine::naming(&state, &ws, &stranger, minutes_ago(5));

        state.adopt_running_engines().await;

        assert_eq!(state.route("eval-lean-1"), None, "a stranger was adopted");
        assert!(state.inner.stacks.lock().await.is_empty());
    }

    /// The pass reports; it never starts. A registered workspace with no engine
    /// stays stopped, with nothing spawned and no database provisioned.
    #[tokio::test]
    async fn a_workspace_with_no_engine_is_left_stopped() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        adopted(&state, json!({ "dir": arm })).await;

        state.adopt_running_engines().await;

        assert!(
            state.inner.stacks.lock().await.is_empty(),
            "nobody asked for this workspace to be running"
        );
        let status = one_status(&state).await;
        assert_eq!(status.health, Health::Unhealthy);
        assert_eq!(status.last_error.as_deref(), Some("not started"));
    }

    /// POST the stop endpoint for `id`, answering with its status alone.
    async fn stop_call(state: &GatewayState, id: &str) -> StatusCode {
        use tower::ServiceExt as _;
        let request = axum::extract::Request::builder()
            .method("POST")
            .uri(format!("/workspaces/{id}/stop"))
            .body(axum::body::Body::empty())
            .unwrap();
        crate::control::router()
            .with_state(state.clone())
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    /// The reported defect. Both gateways on the machine answered 202 to a stop
    /// for a slug that cannot exist. So `stop.sh` posting to the wrong port
    /// looked exactly like posting to the right one, and only its SIGUSR1
    /// fallback ran. The status is the whole signal a shell caller gets.
    #[tokio::test]
    async fn a_stop_for_a_slug_this_gateway_does_not_know_is_a_404() {
        let (state, _root) = adopting_state();
        for id in ["no-such-workspace", "packaged", "myws"] {
            assert_eq!(
                stop_call(&state, id).await,
                StatusCode::NOT_FOUND,
                "'{id}' is not in this gateway's registry"
            );
        }
    }

    /// The other half. A workspace this gateway owns is still a 202, running or
    /// not, so the call stays idempotent. No caller has to know the difference.
    #[tokio::test]
    async fn a_stop_for_a_registered_workspace_is_still_accepted() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        adopted(&state, json!({ "dir": arm })).await;

        assert_eq!(
            stop_call(&state, "eval-lean-1").await,
            StatusCode::ACCEPTED,
            "registered but not running: nothing to stop is not an error"
        );
        assert_eq!(
            stop_call(&state, "eval-lean-1").await,
            StatusCode::ACCEPTED,
            "and stopping it twice is not one either"
        );
    }

    /// POST the start endpoint for `id`, answering with its status alone.
    async fn start_call(state: &GatewayState, id: &str) -> StatusCode {
        use tower::ServiceExt as _;
        let request = axum::extract::Request::builder()
            .method("POST")
            .uri(format!("/workspaces/{id}/start"))
            .body(axum::body::Body::empty())
            .unwrap();
        crate::control::router()
            .with_state(state.clone())
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_start_for_a_slug_this_gateway_does_not_know_is_a_404() {
        let (state, _root) = adopting_state();
        assert_eq!(
            start_call(&state, "no-such-workspace").await,
            StatusCode::NOT_FOUND
        );
        assert!(state.inner.stacks.lock().await.is_empty());
    }

    /// Another window or the picker may have started the workspace a moment
    /// before this Start. The same stack must survive, or its threads would be
    /// interrupted by a respawn.
    #[tokio::test]
    async fn a_start_for_a_running_workspace_is_accepted_and_leaves_its_stack_alone() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let _engine = StubEngine::serving(&state, &ws, minutes_ago(5));
        state.adopt_running_engines().await;
        let before = state
            .inner
            .stacks
            .lock()
            .await
            .get("eval-lean-1")
            .cloned()
            .expect("the engine was adopted");

        assert_eq!(
            start_call(&state, "eval-lean-1").await,
            StatusCode::ACCEPTED
        );
        tokio::task::yield_now().await;

        let after = state
            .inner
            .stacks
            .lock()
            .await
            .get("eval-lean-1")
            .cloned()
            .expect("the stack is still there");
        assert!(Arc::ptr_eq(&before, &after), "a start must not replace it");
    }

    /// A Stop must stick. The engine answers for the whole of its graceful
    /// drain, and reading that as a fresh start would resurrect what the user
    /// just stopped.
    #[tokio::test]
    async fn a_stop_is_not_undone_by_the_engine_it_is_draining() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let _engine = StubEngine::serving(&state, &ws, minutes_ago(5));
        state.adopt_running_engines().await;
        assert_eq!(one_status(&state).await.health, Health::Healthy);

        state.stop_workspace("eval-lean-1", None).await.unwrap();
        state.adopt_running_engines().await;

        assert!(
            state.inner.stacks.lock().await.is_empty(),
            "the draining engine must not be read as somebody starting it"
        );
        assert_eq!(
            one_status(&state).await.last_error.as_deref(),
            Some("not started")
        );
        assert_eq!(state.route("eval-lean-1"), None);
    }

    /// The other half of the same guard, and the shape the eval harness runs:
    /// it releases the arm, then boots its own engine on that port.
    #[tokio::test]
    async fn an_engine_started_after_the_stop_is_adopted() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let engine = StubEngine::serving(&state, &ws, minutes_ago(5));
        state.adopt_running_engines().await;
        state.stop_workspace("eval-lean-1", None).await.unwrap();

        engine.relaunched();
        state.adopt_running_engines().await;

        assert_eq!(
            one_status(&state).await.health,
            Health::Healthy,
            "a later engine is a different engine, and the stop is spent"
        );
    }

    /// A delete can land while a probe is in flight. Installing a stack then
    /// would point a route at whatever is still on the port, for a workspace
    /// whose directory is already in the trash.
    #[tokio::test]
    async fn a_workspace_that_left_the_registry_is_not_adopted() {
        let (state, root) = adopting_state();
        let arm = a_directory(root.path(), "eval-lean-1");
        let ws = adopted(&state, json!({ "dir": arm })).await;
        let _engine = StubEngine::serving(&state, &ws, minutes_ago(5));

        // What a delete landing mid-probe leaves behind.
        state
            .inner
            .registry
            .lock()
            .unwrap()
            .remove("eval-lean-1")
            .unwrap();
        state.adopt_running_engine(ws).await;

        assert!(state.inner.stacks.lock().await.is_empty());
        assert_eq!(state.route("eval-lean-1"), None);
        assert!(
            state.inner.starting.lock().await.is_empty(),
            "the guard must be released on the way out, or nothing can start \
             this address again"
        );
    }

    #[test]
    fn only_an_engine_that_outlived_the_stop_is_adoptable() {
        let stop = chrono::Utc::now();
        let second = chrono::Duration::seconds(1);
        assert!(
            adoptable_after_stop(None, None),
            "never stopped, so there is nothing to guard"
        );
        assert!(adoptable_after_stop(None, Some(minutes_ago(5))));
        assert!(adoptable_after_stop(Some(stop), Some(stop + second)));
        assert!(!adoptable_after_stop(Some(stop), Some(stop - second)));
        assert!(
            !adoptable_after_stop(Some(stop), Some(stop)),
            "started at the stop, so it is the engine being torn down"
        );
        assert!(
            !adoptable_after_stop(Some(stop), None),
            "an engine that names no start time cannot prove it is a new one"
        );
    }

    #[test]
    fn same_path_sees_through_a_symlinked_prefix() {
        // The macOS case this exists for: `/tmp` is a symlink to `/private/tmp`,
        // so a literal comparison reads a correct re-adopt as a repoint.
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        let link = root.path().join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_path(&real, &link));
        assert!(!same_path(&real, &root.path().join("other")));
    }

    #[test]
    fn same_path_distinguishes_unresolvable_paths() {
        let root = tempfile::tempdir().unwrap();
        // Neither side exists, so it degrades to a literal comparison rather
        // than answering yes.
        let missing = root.path().join("gone");
        assert!(same_path(&missing, &missing));
        assert!(!same_path(&missing, &root.path().join("also-gone")));
    }
}
