#![deny(clippy::print_stdout, clippy::print_stderr)]

use lucidos_api::api::create_router_with_api_surface;
use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_engine::engine::thread_lifecycle::ThreadStatus;
use lucidos_engine::engine::SharedEngine;
use lucidos_engine::engine_runtime::build_runtime;
use lucidos_engine::log_legacy;
use lucidos_engine::net_config;
use lucidos_engine::runtime::docker_relay;
use lucidos_owner_lock::engine::TEARDOWN_DEADLINE;
use lucidos_scheduler::scheduler::{MutexSchedulerHandle, SchedulerManager};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal;

mod legacy_routes;
mod stall_probe;
#[cfg(unix)]
mod stray_signal;
mod tcp_boot;
mod teardown_report;
mod wiring;

fn arm_teardown_deadline(deadline: Duration, on_expiry: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(deadline);
        log_legacy!(
            "[Shutdown] Teardown still running after {}s; exiting so a successor can own the workspace",
            deadline.as_secs()
        );
        on_expiry();
    });
}

const HTTP_DRAIN: Duration = Duration::from_secs(10);

async fn shutdown_signal(
    handles: Vec<axum_server::Handle>,
    socket_drain: tokio::sync::watch::Sender<bool>,
    engine: SharedEngine,
    scheduler: Arc<tokio::sync::Mutex<SchedulerManager>>,
) {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let usr1 = async {
        signal::unix::signal(signal::unix::SignalKind::user_defined1())
            .expect("failed to install SIGUSR1 handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let usr1 = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = usr1 => {},
    }

    log_legacy!("\n[Shutdown] Shutting down gracefully...");
    arm_teardown_deadline(TEARDOWN_DEADLINE, || std::process::exit(0));

    let timings = std::sync::Mutex::new(teardown_report::TeardownRecorder::start(
        engine.workspace_path(),
    ));
    let teardown_actor = engine.begin_teardown();

    engine.abort_in_flight_for_restart(teardown_actor).await;
    timings.lock().unwrap().step("abort in-flight turns");

    // INVARIANT: Kill and reap background tasks and terminals before stopping
    // agent sessions, whose shutdown path runs `auto_commit_preserving_marker`
    // in the same worktree. Background tasks and terminals are independent of
    // each other, so they run concurrently.
    tokio::join!(
        async {
            let start = std::time::Instant::now();
            engine.settle_running_background_tasks_at_teardown().await;
            timings
                .lock()
                .unwrap()
                .record("background tasks", start.elapsed());
        },
        async {
            let start = std::time::Instant::now();
            engine
                .terminals
                .teardown(lucidos_engine::engine::bash_background_recovery::REAP_WAIT)
                .await;
            timings.lock().unwrap().record("terminals", start.elapsed());
        },
    );

    engine.shutdown_agent_sessions().await;
    timings.lock().unwrap().step("agent sessions");

    engine.shutdown_active_threads().await;
    timings.lock().unwrap().step("active threads");

    for handle in handles {
        handle.graceful_shutdown(Some(HTTP_DRAIN));
    }
    socket_drain.send_replace(true);

    engine.shutdown_browser().await;
    timings.lock().unwrap().step("browser");

    engine.stop_frontend_preview().await;
    timings.lock().unwrap().step("frontend preview");

    shutdown_mcp_servers(&engine).await;
    timings.lock().unwrap().step("MCP servers");

    if let Err(e) = scheduler.lock().await.shutdown().await {
        log_legacy!("[Shutdown] Error shutting down scheduler: {}", e);
    }
    timings.lock().unwrap().step("scheduler");

    log_legacy!("[Shutdown] Shutdown complete.");
}

async fn shutdown_mcp_servers(engine: &SharedEngine) {
    let mcp = engine.mcp_manager();
    let running: Vec<String> = match mcp.list_servers().await {
        Ok(servers) => servers
            .into_iter()
            .filter(|s| s.running)
            .map(|s| s.id)
            .collect(),
        Err(e) => {
            log_legacy!(
                "[Shutdown] Could not read the MCP servers to stop them: {}",
                e
            );
            return;
        }
    };
    if running.is_empty() {
        return;
    }
    log_legacy!("[Shutdown] Stopping {} MCP server(s)...", running.len());
    futures::future::join_all(running.iter().map(|id| {
        let mcp = mcp.clone();
        async move {
            if let Err(e) = mcp.stop_server(id).await {
                log_legacy!("[Shutdown] Error stopping MCP server '{}': {}", id, e);
            }
        }
    }))
    .await;
}

#[allow(clippy::print_stdout)]
fn metadata_probe() -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    if std::env::args()
        .skip(1)
        .any(|a| a == "--version" || a == "-V")
    {
        println!(
            "Lucidos {} (lucidos-engine {})",
            lucidos_engine::build_identity().release,
            env!("CARGO_PKG_VERSION"),
        );
        return Ok(true);
    }

    if std::env::args().skip(1).any(|a| a == "--build-id") {
        if std::env::args().skip(1).any(|a| a == "--source-state") {
            let state = build_runtime()?
                .block_on(lucidos_engine_boot::engine::engine_version::own_source_state());
            println!("{state}");
        } else {
            println!("{}", lucidos_engine::build_identity().id);
        }
        return Ok(true);
    }

    Ok(false)
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    lucidos_engine::BuildIdentity {
        id: env!("ENGINE_BUILD_ID"),
        release: include_str!("../../../RELEASE").trim_ascii_end(),
        release_dirty: env!("LUCIDOS_RELEASE_DIRTY") == "true",
        engine_version: include_str!("../../lucidos-engine/VERSION").trim(),
    }
    .install();
    // INVARIANT: These come before the engine's own flags. What follows them
    // belongs to another program, such as the `--version` of `git --version`.
    #[cfg(unix)]
    {
        use lucidos_engine_boot::{login_shell, sandboxed_program};

        let mut args = std::env::args_os().skip(1);
        let asked = args.next().unwrap_or_default();
        let asked = asked.to_string_lossy();
        if login_shell::is_asked_by(&asked) {
            return Err(login_shell::become_shell(args).into());
        }
        if sandboxed_program::is_asked_by(&asked) {
            return Err(sandboxed_program::run(args).into());
        }
    }

    if metadata_probe()? {
        return Ok(());
    }

    #[cfg(unix)]
    lucidos_engine_boot::sandboxed_program::prepare();

    if std::env::args().skip(1).any(|a| a == "--wasm-selftest") {
        return match build_runtime()?.block_on(lucidos_api_proxy::jit_selftest()) {
            Ok(()) => {
                log_legacy!("[Selftest] wasm JIT selftest passed");
                Ok(())
            }
            Err(e) => Err(format!("wasm JIT selftest failed: {e}").into()),
        };
    }

    if std::env::args().skip(1).any(|a| a == "--gateway") {
        return Err("`--gateway` was removed from lucidos-engine; run the \
                    `lucidos-gateway` binary instead (ADR 0014)"
            .into());
    }

    if std::env::args().nth(1).as_deref() == Some("restore-archive") {
        return build_runtime()?.block_on(lucidos_engine_boot::restore_archive::run());
    }

    {
        use lucidos_engine_boot::snapshot::{Arguments, Command};

        let command = match std::env::args().nth(1).as_deref() {
            Some("snapshot-restore") => Some(Command::Restore),
            Some("snapshot-recover") => Some(Command::Recover),
            _ => None,
        };
        if let Some(command) = command {
            let args = Arguments::parse(std::env::args().skip(2))?;
            let runtime = build_runtime()?;
            let database_url = lucidos_engine::core::database_url();
            return runtime.block_on(command.run(args, database_url));
        }
    }

    if std::env::args().nth(1).as_deref() == Some("secrets") {
        return build_runtime()?.block_on(lucidos_engine_boot::secrets::run());
    }

    if std::env::args().nth(1).as_deref() == Some("preflight") {
        return build_runtime()?.block_on(run_preflight());
    }

    lucidos_api::api::gateway_stamp::take_stamp_key_from_starter();
    build_runtime()?.block_on(run())
}

async fn run_preflight() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use lucidos_engine::core::secret_store::key_store;

    let workspace = std::env::var("LUCIDOS_WORKSPACE")
        .map_err(|_| "preflight: LUCIDOS_WORKSPACE env var is required")?;
    let scratch = PathBuf::from(workspace).join(".lucidos");
    std::fs::create_dir_all(&scratch)?;
    let store = key_store::resolve()?;
    lucidos_engine_boot::preflight::run(
        &lucidos_engine::core::database_url(),
        &scratch,
        store.as_ref(),
    )
    .await?;
    log_legacy!("[Preflight] This binary boots on a copy of the workspace database");
    Ok(())
}

/// Log once that a stored per-workspace bind is ignored. Every engine binds
/// loopback, and the gateway bind is the only network setting (ADR 0826).
async fn log_ignored_network_bind(engine: &SharedEngine) {
    use lucidos_engine::core::{preferences::PreferenceStore, prefs};
    match PreferenceStore::get_all(engine.pool()).await {
        Ok(stored) => match stored.get(prefs::NETWORK_BIND_RETIRED).map(|v| v.trim()) {
            Some(value) if !value.is_empty() && !value.eq_ignore_ascii_case("loopback") => {
                log_legacy!(
                    "[Startup] This workspace stores network_bind = {value:?}, which is ignored: \
                     engines bind loopback only. Set the gateway bind in the workspace picker's \
                     Network access control to reach Lucidos from other devices (ADR 0826)."
                )
            }
            _ => {}
        },
        Err(e) => log_legacy!("[Startup] could not read stored preferences ({e})"),
    }
}

async fn own_workspace(
    workspace: &std::path::Path,
) -> std::io::Result<lucidos_owner_lock::OwnerLock> {
    use lucidos_owner_lock::{engine, OwnerLock};
    let workspace = workspace.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let successor = OwnerLock::acquire(&engine::successor_lock_path(&workspace))?;
        successor.publish_pid(&engine::successor_pid_path(&workspace))?;
        let lock_path = engine::lock_path(&workspace);
        let lock = match OwnerLock::try_acquire(&lock_path)? {
            Some(lock) => lock,
            None => {
                log_legacy!(
                    "[Startup] Another engine still owns this workspace; waiting for it to exit"
                );
                OwnerLock::acquire(&lock_path)?
            }
        };
        lock.publish_pid(&engine::pid_path(&workspace))?;
        drop(successor);
        log_legacy!("[Startup] Acquired the workspace's owner lock");
        Ok(lock)
    })
    .await
    .map_err(std::io::Error::other)?
}

async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    stall_probe::spawn();
    #[cfg(unix)]
    let stray_signals = stray_signal::install();
    let gateway_span = lucidos_engine::boot_report::GatewayRestartSpan::from_launch_env();
    let launched_as = lucidos_engine::runtime::lucidos_cli::launch_file_id();
    lucidos_engine::net_config::install_crypto_provider();

    lucidos_engine::core::scrub_database_url_from_process_env();
    lucidos_engine::gateway_devices::configure_from_launch_env();

    lucidos_engine_boot::host_setup::prepare();

    let workspace_path = std::env::var("LUCIDOS_WORKSPACE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if PathBuf::from("/workspace").exists() {
                PathBuf::from("/workspace")
            } else {
                PathBuf::from("./workspace")
            }
        });

    lucidos_engine::internal_faults::install(&workspace_path);

    lucidos_engine::core::snapshot::boot_guard::ensure_boot_entry(
        &lucidos_engine::core::database_url(),
    )?;
    lucidos_home::ensure_storage_root(&workspace_path)?;
    log_legacy!("[Startup] Using workspace: {}", workspace_path.display());
    if let Some(static_dir) = std::env::var_os("LUCIDOS_STATIC_DIR") {
        lucidos_engine_boot::register_as_build_watch_consumer(std::path::Path::new(&static_dir));
    }
    let mut boot_stages = lucidos_engine::boot_report::BootStageTimer::start();
    let _owner_lock = own_workspace(&workspace_path).await?;
    let previous_teardown = teardown_report::take_previous(&workspace_path);
    boot_stages.lap("owner lock");

    let api_port_env = std::env::var("LUCIDOS_API_PORT").ok();
    let api_port_raw = api_port_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let api_port = match api_port_raw {
        Some(raw) => raw.parse::<u16>().unwrap_or_else(|e| {
            log_legacy!("[Startup] LUCIDOS_API_PORT={raw:?} is not a port ({e}); using 3000");
            3000
        }),
        None => 3000,
    };
    let tls_cert = std::env::var("LUCIDOS_TLS_CERT")
        .ok()
        .map(|v| v.trim().to_string());
    let tls_key = std::env::var("LUCIDOS_TLS_KEY")
        .ok()
        .map(|v| v.trim().to_string());
    let scheme = net_config::tls_scheme_from(tls_cert.as_deref(), tls_key.as_deref());
    let tls_config = if scheme == net_config::SCHEME_HTTPS {
        let cert = tls_cert.unwrap_or_default();
        let key = tls_key.unwrap_or_default();
        Some(axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?)
    } else {
        None
    };
    let bound_tcp = lucidos_loopback_listener::bind(&[std::net::SocketAddr::from((
        std::net::Ipv4Addr::LOCALHOST,
        api_port,
    ))])
    .inspect_err(|e| log_legacy!("[Startup] cannot bind port {api_port}: {e}"))?;
    if let Some(e) = &bound_tcp.ipv6_loopback_unavailable {
        let port = bound_tcp.port().unwrap_or(api_port);
        log_legacy!(
            "[Startup] {}",
            lucidos_loopback_listener::describe_unavailable(port, e)
        );
    }
    let mut tcp = tcp_boot::BootServer::start(bound_tcp.listeners, tls_config).await?;

    let boot_database_url = lucidos_engine::core::database_url();
    let restore_boot =
        if lucidos_engine::core::snapshot::boot_guard::ensure_normal_boot(&boot_database_url)
            .is_ok()
        {
            None
        } else {
            let guard = lucidos_engine::core::snapshot::first_boot::RestoreBoot::acquire(
                &_owner_lock,
                &workspace_path,
                &boot_database_url,
            )?;
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&boot_database_url)
                .await?;
            let verified = guard.verify(pool.clone()).await?;
            pool.close().await;
            Some(verified)
        };
    lucidos_engine::runtime::lucidos_cli::pin_cli_for_workspace(&workspace_path, launched_as);
    let socket_path = lucidos_engine_socket::path_for(&workspace_path).inspect_err(|e| {
        log_legacy!("[Startup] this workspace has no engine socket: {e}");
    })?;
    if let Some(name) = workspace_path.file_name().and_then(|n| n.to_str()) {
        lucidos_engine::core::keep_awake::set_workspace(name);
    }

    lucidos_memory::memory::apply_default_cache_dir(&workspace_path);

    lucidos_engine::llm::model_prices::read_overrides_from(workspace_path.clone());

    // INVARIANT: A snapshot restore was verified above. From here on, taking the
    // repo lock repairs a wipe before anything writes to the workspace.
    let repair_reports = wiring::history_copy::protect(&workspace_path);
    let held = lucidos_engine::core::repository_lock::lock_workspace_repo().await;
    let migrated_apis = wiring::proxy::migrate_apis_json_if_needed(&held, &workspace_path);
    drop(held);
    match migrated_apis {
        Ok(wiring::proxy::MigrationOutcome::Migrated { backup_path }) => {
            log_legacy!(
                "[Startup] migrated apis.json to pipeline shape (backup at {})",
                backup_path.display()
            );
        }
        Ok(_) => {}
        Err(e) => log_legacy!("[Startup] apis.json migration skipped: {}", e),
    }

    let proxy_load = wiring::proxy::load_proxy_config(&workspace_path);
    let seeded_handshake_scripts = match lucidos_engine::core::handshake_approvals::seed_if_absent(
        &workspace_path,
        &proxy_load.handshake_seed_entries(),
    ) {
        Ok(seeded) => seeded,
        Err(e) => {
            log_legacy!("[Startup] could not seed handshake approvals: {}", e);
            Vec::new()
        }
    };
    for path in &seeded_handshake_scripts {
        log_legacy!(
            "[Startup] approved the handshake script already in use: {}",
            path
        );
    }
    let configured_credential_scopes = proxy_load.credential_scopes();
    let proxy_config_rejections = proxy_load.rejected;
    for rejected in &proxy_config_rejections {
        log_legacy!(
            "[Startup] apis.json: refusing '{}': {}",
            rejected.label(),
            rejected.reason
        );
    }
    let proxy_insecure_transports = proxy_load.insecure;
    for insecure in &proxy_insecure_transports {
        log_legacy!(
            "[Startup] apis.json: '{}' has an unauthenticated transport: {}",
            insecure.provider,
            insecure.reason
        );
    }

    let database_url = lucidos_engine::core::database_url();
    boot_stages.lap("listener and config");
    log_legacy!("[Startup] Connecting to PostgreSQL...");

    let provider_ctx =
        lucidos_engine_boot::provider_context::build_provider_context(&database_url).await;
    boot_stages.sublap("provider context");

    let agent_host = Arc::new(wiring::agent_host::EngineAgentHost);
    let workspace_providers =
        Box::new(lucidos_llm_providers::engine::provider_adapters::ProviderAdapters::default());
    let agent_backend: Arc<dyn lucidos_engine::runtime::AgentBackend> =
        Arc::new(lucidos_runtime::LocalAgentBackend);
    let extracted_drivers = wiring::agent_drivers::builtin_drivers(&provider_ctx.model_registry);
    let engine = lucidos_engine_boot::construction::construct_engine(
        workspace_path.clone(),
        &database_url,
        provider_ctx,
        agent_host,
        workspace_providers,
        agent_backend,
        extracted_drivers,
        restore_boot,
        Some(&mut boot_stages),
    )
    .await?;
    lucidos_engine::internal_faults::start(&workspace_path, engine.event_bus.clone());
    log_legacy!("[Startup] PostgreSQL connected");
    boot_stages.lap("engine setup");

    lucidos_engine_boot::stored_variables::migrate_env_file_to_db(
        engine.pool(),
        &engine.event_bus,
        &workspace_path,
    )
    .await;
    lucidos_engine::core::PreferenceStore::move_legacy_chat_effort(
        engine.pool(),
        &engine.event_bus,
        engine.current_provider().default_model(),
    )
    .await;
    lucidos_engine::core::PreferenceStore::replace_retired_values(engine.pool(), &engine.event_bus)
        .await;
    engine.upgrade_chat_ladder_from_enabled().await;
    lucidos_engine::core::environment_variables::apply_to_process_env(engine.pool()).await;
    lucidos_engine_boot::stored_variables::announce_unloaded_variables(
        engine.pool(),
        &engine.event_bus,
    )
    .await;
    if let Err(e) = lucidos_engine::diagnostic_log::start(&workspace_path) {
        log_legacy!("[Startup] diagnostic log not started: {e}");
    }

    if !proxy_config_rejections.is_empty() {
        let summary = proxy_config_rejections
            .iter()
            .map(|r| format!("{}: {}", r.label(), r.reason))
            .collect::<Vec<_>>()
            .join("\n");
        engine
            .event_bus
            .emit_or_log(
                lucidos_engine::engine::event_bus::BusEvent::System(
                    lucidos_engine::engine::event_bus::SystemEvent::NotificationCreated {
                        id: uuid::Uuid::new_v4().to_string(),
                        title: "Proxy config problem".to_string(),
                        message: format!(
                            "Lucidos will not serve these entries in \
                             data/config/apis.json, and a call to one answers 502. \
                             Everything else in the file still works.\n\n{summary}"
                        ),
                        task_id: None,
                        app_id: None,
                        thread_id: None,
                        event_id: None,
                        tap: Default::default(),
                        actor: None,
                        audience: None,
                        push_group: None,
                    },
                ),
                "[Proxy] apis.json NotificationCreated",
            )
            .await;
        engine
            .event_bus
            .emit_or_log(
                lucidos_engine::engine::event_bus::BusEvent::System(
                    lucidos_engine::engine::event_bus::SystemEvent::ProxyConfigRejected {
                        rejected: proxy_config_rejections,
                    },
                ),
                "[Proxy] ProxyConfigRejected",
            )
            .await;
    }

    if !proxy_insecure_transports.is_empty() {
        let summary = proxy_insecure_transports
            .iter()
            .map(|i| format!("{}: {}", i.provider, i.reason))
            .collect::<Vec<_>>()
            .join("\n");
        engine
            .event_bus
            .emit_or_log(
                lucidos_engine::engine::event_bus::BusEvent::System(
                    lucidos_engine::engine::event_bus::SystemEvent::NotificationCreated {
                        id: uuid::Uuid::new_v4().to_string(),
                        title: "Proxy transport is not authenticated".to_string(),
                        message: format!(
                            "Anyone on the network path to these providers can read \
                             the credentials Lucidos sends them.\n\n{summary}"
                        ),
                        task_id: None,
                        app_id: None,
                        thread_id: None,
                        event_id: None,
                        tap: Default::default(),
                        actor: None,
                        audience: None,
                        push_group: None,
                    },
                ),
                "[Proxy] insecure transport NotificationCreated",
            )
            .await;
    }

    match lucidos_engine::core::CredentialStore::infer_undeclared_scopes(
        engine.pool(),
        &engine.event_bus,
        &configured_credential_scopes,
    )
    .await
    {
        Ok(scoped) => {
            for (name, base_url) in scoped {
                log_legacy!("[Startup] scoped credential '{}' to {}", name, base_url);
            }
        }
        Err(e) => log_legacy!("[Startup] could not infer credential scopes: {}", e),
    }

    if !seeded_handshake_scripts.is_empty() {
        for path in &seeded_handshake_scripts {
            engine
                .event_bus
                .emit_or_log(
                    lucidos_engine::engine::event_bus::BusEvent::System(
                        lucidos_engine::engine::event_bus::SystemEvent::HandshakeScriptApproved {
                            path: path.clone(),
                            source:
                                lucidos_engine::core::handshake_approvals::ApprovalSource::Seeded,
                            actor: None,
                        },
                    ),
                    "[Proxy] HandshakeScriptApproved",
                )
                .await;
        }
        engine
            .event_bus
            .emit_or_log(
                lucidos_engine::engine::event_bus::BusEvent::System(
                    lucidos_engine::engine::event_bus::SystemEvent::NotificationCreated {
                        id: uuid::Uuid::new_v4().to_string(),
                        title: "Approved your handshake scripts".to_string(),
                        message: format!(
                            "Lucidos now runs an auth handshake script only if it \
                             recorded who wrote it. Lucidos approved the scripts \
                             already in use as they stand:\n\n{}\n\nEdit one outside \
                             Lucidos and it stops running until you approve it again.",
                            seeded_handshake_scripts.join("\n")
                        ),
                        task_id: None,
                        app_id: None,
                        thread_id: None,
                        event_id: None,
                        tap: Default::default(),
                        actor: None,
                        audience: None,
                        push_group: None,
                    },
                ),
                "[Proxy] handshake seed NotificationCreated",
            )
            .await;
    }

    let event_store = engine.event_store().clone();
    let embedder = engine.embedder().clone();

    let shared_engine: SharedEngine = Arc::new(engine);
    shared_engine.set_self_arc(&shared_engine);
    let _event_wait = wiring::event_wait::register(&shared_engine).await;
    let guard_service = wiring::guard::register(&shared_engine);
    let wired_memory = wiring::memory::init_and_register(&shared_engine).await;
    let memory_index = shared_engine.memory_index().cloned();
    let scheduler_host = wiring::scheduler::register_scheduler(&shared_engine);

    shared_engine.session_spawn_gate.hold();
    let serving = shared_engine.session_spawn_gate.subscribe();
    let event_hooks = Arc::new(lucidos_event_hooks::WorkspaceHooks);
    let _ = shared_engine.event_hook_catalog.set(event_hooks.clone());
    wiring::voice::register(&shared_engine);
    wiring::git::register(&shared_engine);
    let landing = wiring::landing::register(&shared_engine);
    wiring::proxy::register(&shared_engine)?;
    wiring::tools::register(&shared_engine);
    wiring::chat::register(&shared_engine);
    wiring::agent_session::register(&shared_engine);
    wiring::agent_loop::register(&shared_engine);
    let asker = Arc::new(lucidos_event_hooks::WorkspaceHookAsker::new(
        &shared_engine,
        serving.clone(),
    ));
    if let Err(e) = shared_engine
        .event_bus
        .install_event_hook_asker(asker)
        .await
    {
        log_legacy!("[Boot] The armed event hooks were not preloaded: {e}");
    }
    lucidos_engine::engine::user_only_message_delivery::start(&shared_engine);
    lucidos_engine::engine::coding_agent_updates::start(&shared_engine);
    shared_engine.event_bus.hold_parent_wakes();
    shared_engine.start_parent_callback_listener();
    wiring::landing::start_early_drivers(&landing);
    lucidos_engine::gateway_users::enable();
    lucidos_engine::gateway_devices::enable(
        shared_engine.pool.clone(),
        shared_engine.event_bus.clone(),
    );
    lucidos_engine_boot::follow_main::spawn(&shared_engine);
    wiring::landing::start_post_follow_main_drivers(&landing);
    lucidos_agent_loop::engine::agent_recovery::start_archive_request_resolver(&shared_engine);
    wired_memory.spawn_embedder_load(&shared_engine);
    lucidos_engine::boot_report::report(lucidos_engine::boot_report::RECOVERING);
    boot_stages.lap("pre-recovery setup");

    let scheduler_pool = shared_engine.pool().clone();
    let trigger_setup = tokio::spawn(async move {
        let mut timing = lucidos_engine::boot_report::BootStageTimer::start();
        let mut scheduler = SchedulerManager::new(scheduler_host, scheduler_pool).await?;
        timing.lap("scheduler construction");
        scheduler.prepare_trigger_registry(&mut timing).await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((scheduler, timing))
    });

    lucidos_engine::engine::supervisor_respawn_sidecar::emit_if_present(
        &workspace_path,
        &shared_engine.event_bus,
    )
    .await;

    lucidos_engine::engine::permission::tool_grants::import_legacy_files(
        &shared_engine.event_bus,
        &shared_engine.grants_dir(),
    )
    .await;
    boot_stages.sublap("legacy grant files");
    lucidos_agent_loop::engine::agent_recovery::recover_orphan_cc_permission_requests(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    boot_stages.sublap("agent permission requests");
    lucidos_guard::engine::command_permission::recover_orphan_command_permission_requests(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    lucidos_guard::engine::mcp_permission::recover_orphan_mcp_permission_requests(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    boot_stages.sublap("command and MCP permission requests");
    lucidos_agent_session::engine::agent_session::side_question::recover_unsettled_side_questions(
        &shared_engine,
    )
    .await;
    boot_stages.sublap("side questions");
    lucidos_engine::engine::form_requests::expire_memory_backed_requests(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    boot_stages.sublap("form requests");
    wiring::voice::settle_orphan_voice_sessions(shared_engine.pool(), &shared_engine.event_bus)
        .await;
    boot_stages.sublap("voice sessions");
    boot_stages.lap("orphan requests");

    if let Err(e) = sqlx::query(&format!(
        "UPDATE thread_summaries SET status = {}, coding_agent_is_external_repo = FALSE \
         WHERE status = {} AND coding_agent_change_state <> '{}' AND source IN ('coding_agent', 'claude_code')",
        ThreadStatus::Idle.sql_literal(),
        ThreadStatus::Waiting.sql_literal(),
        lucidos_engine::engine::thread_lifecycle::ChangeStateKind::Proposed.as_str(),
    ))
    .execute(shared_engine.pool())
    .await
    {
        log_legacy!("[Startup] Failed to reset orphaned waiting threads: {}", e);
    }

    if let Err(e) = lucidos_engine::engine::home_thread::ensure_home_thread(
        &shared_engine.event_bus,
        shared_engine.pool(),
    )
    .await
    {
        log_legacy!("[Startup] Failed to create the home thread: {}", e);
    }

    lucidos_agent_loop::engine::todo_consumer::spawn(shared_engine.clone());
    boot_stages.lap("summary resets");

    for driver in shared_engine.agent_registry().iter() {
        driver.sweep_stale_session_files(shared_engine.workspace_path());
    }

    boot_stages.sublap("stale session files");
    let recovering_threads =
        lucidos_agent_loop::engine::agent_recovery::recover_orphaned_worktrees(
            &shared_engine,
            &mut boot_stages,
        )
        .await;
    boot_stages.lap("worktree recovery");

    lucidos_chat::engine::chat::recovery::recover_orphan_tool_calls(&shared_engine).await;
    boot_stages.lap("orphan tool calls");

    lucidos_chat::engine::chat::recovery::recover_orphaned_threads(
        &shared_engine,
        &recovering_threads,
    )
    .await;
    boot_stages.lap("chat recovery");

    lucidos_agent_loop::engine::agent_recovery::settle_orphaned_live_threads(
        shared_engine.pool(),
        &shared_engine.event_bus,
        &recovering_threads.iter().copied().collect(),
    )
    .await;
    boot_stages.sublap("orphaned live threads");

    lucidos_agent_loop::engine::agent_recovery::settle_stranded_trigger_runs(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    boot_stages.sublap("stranded trigger runs");

    if let Err(e) =
        lucidos_engine::engine::event_bus::EventBus::rebuild_children_counts(shared_engine.pool())
            .await
    {
        log_legacy!("[Startup] Failed to reconcile the child counts: {}", e);
    }

    if let Err(e) = lucidos_engine::engine::event_bus::EventBus::rebuild_blocking_descendant_count(
        shared_engine.pool(),
    )
    .await
    {
        log_legacy!(
            "[Startup] Failed to reconcile blocking_descendant_count: {}",
            e
        );
    }
    boot_stages.sublap("descendant counts");

    lucidos_agent_loop::engine::agent_recovery::withdraw_incomplete_pending_changes_on_startup(
        shared_engine.pool(),
        &shared_engine.event_bus,
    )
    .await;
    boot_stages.sublap("incomplete pending changes");

    lucidos_agent_loop::engine::agent_recovery::refresh_branch_work_on_startup(
        shared_engine.pool(),
        shared_engine.workspace_path(),
    )
    .await;
    boot_stages.sublap("branch work refresh");
    boot_stages.lap("has-diff sweep");

    let held_back_sweep_waits = !matches!(
        shared_engine
            .event_bus
            .any_hooks_armed_on("ChangeProposed")
            .await,
        Ok(false)
    );
    let held_back_sweep_waits = held_back_sweep_waits
        || !matches!(
            shared_engine
                .event_bus
                .any_hooks_armed_on(lucidos_engine::core::event_hooks::PROPOSAL_CHECK_EVENT,)
                .await,
            Ok(false)
        );
    if !held_back_sweep_waits {
        lucidos_agent_loop::engine::agent_recovery::propose_held_back_changes_on_startup(
            shared_engine.pool(),
            &shared_engine.event_bus,
            shared_engine.workspace_path(),
        )
        .await;
    }

    lucidos_agent_loop::engine::agent_recovery::reconcile_emptied_changes_on_startup(
        &shared_engine,
    )
    .await;
    boot_stages.lap("change reconcile");

    lucidos_guard::engine::permission::batch::close_cut_off_batches_on_startup(
        &shared_engine.event_bus,
    )
    .await;

    {
        let engine = shared_engine.clone();
        tokio::spawn(async move {
            lucidos_agent_loop::engine::agent_recovery::set_aside_archived_branch_work_on_startup(
                &engine,
            )
            .await
        });
    }

    lucidos_engine::engine::thread_hold::hold_set_aside_changes(&shared_engine.event_bus, None)
        .await;
    boot_stages.sublap("cut-off batches and set-aside holds");

    shared_engine
        .event_bus
        .refire_unprocessed_child_completions()
        .await;

    lucidos_engine::engine::card_hold::refire_owed_child_report_offers_at_boot(
        &shared_engine,
        &recovering_threads,
    )
    .await;
    boot_stages.sublap("child completions and report offers");

    shared_engine.event_bus.reset_keep_alive_turns().await;
    boot_stages.sublap("keep-alive reset");

    let (mut scheduler, trigger_timing) = trigger_setup.await??;
    boot_stages.sublap("trigger registry join");
    boot_stages.record_concurrent("trigger registry setup", trigger_timing);

    shared_engine.start_wait_reentry_consumer();
    shared_engine.start_event_wait_dispatcher();
    lucidos_agent_session::engine::agent_session::background_task::start_background_task_reaper(
        &shared_engine,
    );
    boot_stages.sublap("wait consumers");
    lucidos_engine::engine::terminal::lifecycle::recover_at_boot(&shared_engine).await;
    boot_stages.sublap("terminals");
    lucidos_engine::engine::terminal::lifecycle::start(&shared_engine);
    shared_engine.refire_unresolved_wait_reentries().await;
    boot_stages.sublap("wait reentries");

    shared_engine
        .settle_abandoned_background_tasks(&mut boot_stages)
        .await;

    shared_engine.rebuild_event_waits().await;
    boot_stages.sublap("event wait rebuild");
    boot_stages.lap("event waits");

    let released = shared_engine.event_bus.release_held_parent_wakes();
    if released > 0 {
        log_legacy!("[Startup] Released {released} parent wake(s) held during recovery");
    }

    shared_engine
        .agent_session_port()
        .expect("AgentSessionPort registered")
        .begin_allowed_starts_on_startup(&shared_engine)
        .await;

    lucidos_chat::engine::chat::process::parked_hook_starts::resume_answered_hook_starts_on_startup(
        &shared_engine,
    )
    .await;

    wiring::landing::recover(&landing, &mut boot_stages).await;
    boot_stages.lap("apply recovery");

    wired_memory.spawn_memory_consumer();
    lucidos_engine_boot::config_change_notifications::spawn(
        shared_engine.event_bus.clone(),
        shared_engine.pool().clone(),
    );
    lucidos_engine_boot::engine::change_summary_consumer::spawn(shared_engine.clone());
    lucidos_engine_boot::engine::pending_change_watch::spawn(shared_engine.clone());
    lucidos_engine::engine::card_queue::spawn(shared_engine.clone());
    lucidos_engine::engine::raw_credential_cleanup::spawn(shared_engine.clone());
    wiring::guard::spawn_words(&guard_service);
    wired_memory.spawn_summary_tree();
    lucidos_agent_loop::engine::agent_recovery::spawn_branch_work_net(shared_engine.clone());
    lucidos_chat::engine::successor::start_pending_successor_sessions(shared_engine.clone()).await;

    shared_engine.agent_registry().start_model_discovery(
        shared_engine.pool().clone(),
        shared_engine.workspace_path().to_path_buf(),
    );

    wiring::git::spawn_workers(&shared_engine, workspace_path.clone());
    wiring::history_copy::spawn_workers(&shared_engine, repair_reports);
    wiring::agent_cache::spawn_pruner();

    lucidos_engine_boot::engine::spawn_request_consumer::start_spawn_dispatch(&shared_engine);

    lucidos_chat::engine::thread_triage::archivable_count::ArchivableCountWorker::spawn(
        shared_engine.pool().clone(),
        std::sync::Arc::new(shared_engine.event_bus.clone()),
    );

    boot_stages.sublap("startup workers");
    let mut resumed_switch_threads: std::collections::HashSet<uuid::Uuid> = shared_engine
        .resume_pending_switches()
        .await
        .into_iter()
        .collect();
    boot_stages.sublap("agent switch requests");

    let _watchdog_handle =
        lucidos_agent_session::engine::agent_session::external_watchdog::spawn_external_watchdog(
            &shared_engine,
        );

    shared_engine.thread_queue.begin_boot_recovery();
    shared_engine.thread_queue.recover_persisted_entries().await;
    boot_stages.sublap("persisted thread queue");

    shared_engine.thread_queue.spawn_drain_hint_subscriber();

    resumed_switch_threads.extend(
        lucidos_chat::engine::chat::recovery::resume_pending_chat_switches(&shared_engine).await,
    );
    boot_stages.sublap("chat switch requests");

    lucidos_agent_loop::engine::agent_recovery::settle_agent_switch_threads(
        &shared_engine,
        &resumed_switch_threads,
    )
    .await;
    boot_stages.sublap("unresumed agent settlement");
    boot_stages.lap("switch resumes");

    let pool = shared_engine.pool().clone();
    scheduler.finish_preparation(&mut boot_stages).await;
    let subscriber = scheduler.trigger_event_subscriber();
    let scheduler = Arc::new(tokio::sync::Mutex::new(scheduler));
    let scheduler_handle = MutexSchedulerHandle::new(scheduler.clone());

    lucidos_engine_boot::release_notice_boot::seed_cursor_at_startup(
        shared_engine.pool(),
        &shared_engine.trigger_configs,
    )
    .await;

    boot_stages.sublap("release notice cursor");
    boot_stages.lap("scheduler preparation");

    log_ignored_network_bind(&shared_engine).await;

    lucidos_engine_boot::choose_boot_frontend().await;
    let started_at = chrono::Utc::now();
    let app = create_router_with_api_surface(
        shared_engine.clone(),
        pool,
        event_store,
        embedder,
        memory_index,
        workspace_path,
        scheduler_handle,
        started_at,
        event_hooks,
        legacy_routes::legacy_coding_agent_alias_routes()
            .merge(wiring::proxy::routes())
            .merge(wiring::api_threads::routes())
            .merge(wiring::api_diagnostics::routes()),
        wiring::api_threads::surface(),
    );
    shared_engine.record_engine_version_activated().await;
    let _served_frontend_sync =
        lucidos_engine_boot::frontend_tasks::spawn_served_frontend_sync(shared_engine.clone());
    let _build_watch_tracking =
        lucidos_engine_boot::frontend_tasks::spawn_build_watch_tracking(shared_engine.clone());
    let _version_status_watch =
        lucidos_engine_boot::version_watch::spawn_version_status_watch(shared_engine.clone());
    let _store_upkeep =
        lucidos_engine_boot::frontend_tasks::spawn_store_upkeep(shared_engine.clone());
    lucidos_engine_boot::frontend_tasks::spawn_main_review(shared_engine.clone());
    lucidos_engine_boot::frontend_tasks::init_frontend_preview(shared_engine.clone());
    let _db_health_probe = lucidos_engine_boot::db_health_probe::spawn(shared_engine.clone());
    let aux_backfill = shared_engine.clone();
    tokio::spawn(async move {
        match lucidos_engine::core::aux_context_backfill::backfill_auxiliary_captures(
            aux_backfill.pool(),
            &aux_backfill.event_bus,
        )
        .await
        {
            Ok(0) => {}
            Ok(n) => log_legacy!(
                "[AuxContextBackfill] reconstructed {} auxiliary model call(s)",
                n
            ),
            Err(e) => log_legacy!("[AuxContextBackfill] failed: {}", e),
        }
    });

    if !lucidos_engine::gateway_users::await_first_answer().await {
        let engine = shared_engine.clone();
        tokio::spawn(async move {
            lucidos_api::api::announce_users_if_changed(
                &engine.event_bus,
                lucidos_engine::gateway_users::late_first_answer(),
            )
            .await;
        });
    }

    // INVARIANT: Keep scheduler routes behind the mutex until cron registration
    // and backup setup are complete.
    let mut scheduler_start = scheduler.lock().await;
    scheduler_start.prepare_backup_schedule().await;
    let socket_listener = lucidos_engine_socket::bind(&socket_path).inspect_err(|e| {
        log_legacy!("[Startup] cannot bind the engine socket: {e}");
    })?;
    log_legacy!("[Startup] Engine socket at {}", socket_path.display());
    let docker_relay = lucidos_engine_socket::owner_only_subdir(
        "docker",
        shared_engine.workspace_path(),
        docker_relay::LONGEST_NAME,
    )
    .and_then(|folder| {
        docker_relay::start(
            shared_engine.pool().clone(),
            folder,
            lucidos_engine_socket::bind,
            shared_engine.event_bus.subscribe(),
        )
    });
    if let Err(e) = docker_relay {
        log_legacy!("[Startup] Agents cannot use Docker, since its relay did not open: {e}");
    }
    let (socket_drain, socket_draining) = tokio::sync::watch::channel(false);
    if held_back_sweep_waits {
        let engine = shared_engine.clone();
        let mut serving = serving.clone();
        tokio::spawn(async move {
            if serving.wait_for(|serving| *serving).await.is_ok() {
                lucidos_agent_loop::engine::agent_recovery::propose_held_back_changes_on_startup(
                    engine.pool(),
                    &engine.event_bus,
                    engine.workspace_path(),
                )
                .await;
            }
        });
    }
    boot_stages.lap("router");
    log_legacy!("[Startup] Boot stages: {}", boot_stages.summary());
    shared_engine
        .event_bus
        .emit_or_log(
            BusEvent::System(SystemEvent::EngineBootCompleted {
                total_ms: boot_stages.total_ms(),
                stages: boot_stages.into_stages(),
                previous_teardown,
                gateway_span,
            }),
            "[Startup] EngineBootCompleted",
        )
        .await;

    let socket_server = tokio::spawn(lucidos_api::api::engine_socket::serve(
        socket_listener,
        socket_path.clone(),
        app.clone(),
        socket_draining,
        HTTP_DRAIN,
    ));
    #[cfg(unix)]
    if let Some(watch) = stray_signals {
        stray_signal::record_into(shared_engine.clone(), watch);
    }
    let shutdown = tokio::spawn(shutdown_signal(
        tcp.handles().to_vec(),
        socket_drain,
        shared_engine.clone(),
        scheduler.clone(),
    ));
    tcp.publish(app);
    log_legacy!(
        "[Startup] API server listening on {}://{}  (loopback only)",
        scheme,
        tcp.address()
    );
    scheduler_start.start(subscriber).await?;
    drop(scheduler_start);
    shared_engine.thread_queue.start_draining();
    shared_engine.session_spawn_gate.open();
    tokio::spawn(
        lucidos_engine::engine::event_bus::turn_state::backfill_after_serving(
            shared_engine.pool().clone(),
            serving,
        ),
    );
    serve_until_shutdown(tcp.join(), async {
        if let Err(e) = socket_server.await {
            log_legacy!("[API] Engine socket task failed: {e}");
        }
    })
    .await?;

    if let Err(e) = shutdown.await {
        log_legacy!("[Shutdown] teardown task failed: {e}");
    }
    Ok(())
}

async fn serve_until_shutdown<T, E>(
    tcp: impl std::future::Future<Output = Result<T, E>>,
    socket: impl std::future::Future<Output = ()>,
) -> Result<(), E> {
    tokio::pin!(tcp);
    tokio::pin!(socket);
    tokio::select! {
        served = &mut tcp => {
            served?;
            socket.await;
        }
        () = &mut socket => {
            tcp.await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod ownership_tests {
    use super::{arm_teardown_deadline, own_workspace};
    use std::time::Duration;

    #[test]
    fn a_teardown_that_never_finishes_still_expires() {
        let (tx, rx) = std::sync::mpsc::channel();
        arm_teardown_deadline(Duration::from_millis(1), move || tx.send(()).unwrap());
        rx.recv().expect("the deadline fired");
    }

    #[test]
    fn the_stop_signal_arms_the_teardown_deadline() {
        let source = include_str!("main.rs");
        let start = source
            .find("async fn shutdown_signal(")
            .expect("shutdown_signal exists");
        let body = &source[start..start + source[start..].find("\n}\n").expect("it ends")];
        let signalled = body.find("tokio::select!").expect("it waits for a signal");
        let armed = body
            .find("arm_teardown_deadline(TEARDOWN_DEADLINE")
            .expect("the stop path arms the teardown deadline");
        let teardown = body.find("begin_teardown()").expect("it tears down");
        assert!(
            signalled < armed && armed < teardown,
            "armed on the signal, before teardown"
        );
    }

    #[test]
    fn the_workspace_is_a_storage_root_before_it_is_owned() {
        let source = include_str!("main.rs");
        let body = &source[source.find("async fn run()").expect("run() exists")..];
        let asserted = body
            .find("ensure_storage_root(&workspace_path)")
            .expect("run() makes the workspace a storage root");
        let owned = body
            .find("own_workspace(&workspace_path)")
            .expect("run() takes the workspace's owner lock");
        assert!(
            asserted < owned,
            "the owner lock writes into the workspace first"
        );
    }

    #[test]
    fn the_owner_lock_comes_before_anything_stateful() {
        let source = include_str!("main.rs");
        let body = &source[source.find("async fn run()").expect("run() exists")..];
        let owned = body
            .find("own_workspace(&workspace_path)")
            .expect("run() takes the workspace's owner lock");
        for stateful in [
            "PgPoolOptions",
            "boot_report::report",
            "recover_orphaned",
            "lucidos_engine_socket::bind",
            "lucidos_loopback_listener::bind",
        ] {
            let at = body
                .find(stateful)
                .unwrap_or_else(|| panic!("{stateful} moved"));
            assert!(owned < at, "{stateful} runs before the owner lock is held");
        }
    }

    #[test]
    fn the_boot_report_opens_with_the_owner_lock_wait() {
        let source = include_str!("main.rs");
        let body = &source[source.find("async fn run()").expect("run() exists")..];
        let timer = body
            .find("BootStageTimer::start()")
            .expect("run() times its stages");
        let owned = body.find("own_workspace(&workspace_path)").unwrap();
        let first_lap = body.find("boot_stages.lap(").unwrap();
        assert!(timer < owned && owned < first_lap);
        assert!(body[first_lap..].starts_with("boot_stages.lap(\"owner lock\")"));
        assert!(
            body.contains("previous_teardown,"),
            "the record carries the teardown"
        );
    }

    #[tokio::test]
    async fn a_successor_owns_the_workspace_only_after_its_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = lucidos_owner_lock::engine::lock_path(dir.path());
        let pid_path = lucidos_owner_lock::engine::pid_path(dir.path());
        let predecessor = lucidos_owner_lock::OwnerLock::acquire(&lock_path).unwrap();
        std::fs::write(&pid_path, "4242").unwrap();

        let workspace = dir.path().to_path_buf();
        let successor = tokio::spawn(async move { own_workspace(&workspace).await });
        while lucidos_owner_lock::engine::waiting_pid(dir.path()).is_none() {
            tokio::task::yield_now().await;
        }
        assert!(
            !successor.is_finished(),
            "the successor ran while the predecessor lived"
        );
        assert_eq!(std::fs::read_to_string(&pid_path).unwrap(), "4242");
        assert_eq!(
            lucidos_owner_lock::engine::waiting_pid(dir.path()),
            Some(std::process::id())
        );

        drop(predecessor);
        let lock = successor.await.unwrap().expect("the lock frees");
        assert_eq!(
            lucidos_owner_lock::engine::live_pid(dir.path()),
            Some(std::process::id())
        );
        assert_eq!(lucidos_owner_lock::engine::waiting_pid(dir.path()), None);
        drop(lock);
    }
}

#[cfg(test)]
mod tcp_bind_tests {
    #[test]
    fn turn_state_backfill_starts_after_serving() {
        let source = include_str!("main.rs");
        let body = source.split_once("mod tcp_bind_tests").unwrap().0;
        let publish = body.find("tcp.publish(app)").unwrap();
        let open = body.find("session_spawn_gate.open()").unwrap();
        let backfill = body.find("turn_state::backfill_after_serving(").unwrap();
        assert!(publish < open && open < backfill);
    }

    #[test]
    fn boot_report_is_written_before_either_router_serves() {
        let source = include_str!("main.rs");
        let body = source.split_once("mod tcp_bind_tests").unwrap().0;
        let recovery = body
            .find("scheduler_start.prepare_backup_schedule().await")
            .unwrap();
        let record = body
            .find("SystemEvent::EngineBootCompleted {")
            .expect("boot records timings");
        let socket = body
            .find("tokio::spawn(lucidos_api::api::engine_socket::serve(")
            .unwrap();
        let tcp = body.find("tcp.publish(app)").unwrap();
        assert!(recovery < record && record < socket && record < tcp);
    }

    #[test]
    fn the_scheduler_activates_after_api_publication() {
        let source = include_str!("main.rs");
        let body = source.split_once("mod tcp_bind_tests").unwrap().0;
        let prepare = body
            .find("scheduler.finish_preparation(&mut boot_stages).await")
            .unwrap();
        let seed = body
            .find("release_notice_boot::seed_cursor_at_startup(")
            .unwrap();
        let subscribe = body.find("scheduler.trigger_event_subscriber()").unwrap();
        let backup = body
            .find("scheduler_start.prepare_backup_schedule().await")
            .unwrap();
        let socket = body
            .find("tokio::spawn(lucidos_api::api::engine_socket::serve(")
            .unwrap();
        let publish = body.find("tcp.publish(app)").unwrap();
        let start = body
            .find("scheduler_start.start(subscriber).await?")
            .unwrap();
        let drain = body.find("thread_queue.start_draining()").unwrap();
        assert!(prepare < subscribe && subscribe < seed && seed < backup && backup < socket);
        assert!(socket < publish && publish < start && start < drain);
    }

    #[test]
    fn trigger_replay_overlaps_recovery_and_precedes_trigger_consumers() {
        let body = include_str!("main.rs")
            .split_once("mod tcp_bind_tests")
            .unwrap()
            .0;
        let locate = |needle: &str| body.find(needle).unwrap();
        let setup = locate("let trigger_setup = tokio::spawn");
        let replay = locate("scheduler.prepare_trigger_registry(&mut timing).await?");
        let orphans = locate("agent_recovery::recover_orphan_cc_permission_requests(");
        let join = locate("trigger_setup.await??");
        let wait_consumers = locate("shared_engine.start_wait_reentry_consumer()");
        let hook_starts = locate("resume_answered_hook_starts_on_startup(");
        let queue = locate("thread_queue.recover_persisted_entries().await");
        let finish = locate("scheduler.finish_preparation(&mut boot_stages).await");
        assert!(setup < replay && replay < orphans && orphans < join);
        assert!(join < wait_consumers && wait_consumers < hook_starts);
        assert!(hook_starts < queue && queue < finish);
    }

    #[test]
    fn the_api_port_binds_through_the_loopback_pair() {
        let source = include_str!("main.rs");
        let tests = source
            .find("mod tcp_bind_tests")
            .expect("this module exists");
        let body = &source[..tests];
        let tcp_bind = body
            .find("lucidos_loopback_listener::bind(&[std::net::SocketAddr::from((")
            .expect("the API port binds through the loopback pair");
        let tcp_boot = body
            .find("tcp_boot::BootServer::start(")
            .expect("boot serves a startup response");
        assert!(tcp_bind < tcp_boot);
        for startup_step in [
            "RestoreBoot::acquire(",
            "construction::construct_engine(",
            "session_spawn_gate.hold()",
            "agent_recovery::start_archive_request_resolver(",
            "agent_recovery::recover_orphan_cc_permission_requests(",
        ] {
            let step = body.find(startup_step).expect("boot still runs this step");
            assert!(
                tcp_boot < step,
                "the API port must be listening before {startup_step}"
            );
        }
        let switch_recovery = body
            .find("agent_recovery::settle_agent_switch_threads(")
            .expect("boot recovers switch threads");
        let socket_bind = body
            .find("lucidos_engine_socket::bind(")
            .expect("boot binds the engine socket");
        let publish = body
            .find("tcp.publish(app)")
            .expect("boot publishes the live router");
        let resume = body
            .find("session_spawn_gate.open()")
            .expect("boot releases the session spawn gate");
        assert!(tcp_boot < switch_recovery);
        assert!(switch_recovery < socket_bind && socket_bind < publish && publish < resume);
        for late_bind in ["axum_server::bind(", "axum_server::bind_rustls("] {
            assert!(
                !body.contains(late_bind),
                "{late_bind} binds inside serve, so it would skip the [::1] half"
            );
        }
    }
}
