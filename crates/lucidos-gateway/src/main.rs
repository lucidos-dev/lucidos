#![deny(clippy::print_stdout, clippy::print_stderr)]

use lucidos_gateway_base::{diagnostic_log, disposable, BoxError, LUCIDOS_RELEASE};

mod device_names_api;
mod diagnostic_once;
mod diagnostic_report;
mod diagnostic_transport;

mod approval_keys;
mod auth_api;
mod badge_events;
mod badge_return;
mod broker;
#[cfg(test)]
mod chain_tests;
mod cleanup_flow;
mod client_log;
mod control;
mod control_jobs;
mod engine_builds;
mod engine_signal;
mod external_address;
mod frontend_preview;
mod gateway_hop;
mod gateway_protocol;
mod hook_socket;
mod host_logs;
mod live_connections;
mod local_updates;
mod net_config;
#[cfg(test)]
mod notification_count_tests;
mod nudge;
mod oauth_callback;
mod pairing;
mod pairing_qr;
mod pairing_requests;
mod peer_connection;
mod peers;
#[cfg(test)]
mod preference_test_keys;
#[cfg(test)]
mod private_child;
mod proxy;
mod relay;
mod relay_navigation;
mod relay_probe_cache;
mod relay_timing;
mod relocation_flow;
mod remote_browser;
mod remote_gateways;
mod remote_workspaces;
mod restore_upload;
mod return_access;
#[cfg(test)]
mod route_list_tests;
mod row_subscription;
#[cfg(test)]
mod row_subscription_tests;
mod server;
mod stack;
mod stamp_handover;
#[cfg(unix)]
mod stray_signal;
mod tailnet_status;
mod trash_flow;
mod users_api;
#[cfg(test)]
mod value_pins_tests;
mod workspace_calls;
mod workspace_operations;
mod workspace_order;

const WORKER_THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;

pub const BOOT_FAILED_MARKER: &str = "[gateway] boot failed:";

fn boot_failure_line(err: impl std::fmt::Display) -> String {
    format!("{BOOT_FAILED_MARKER} {err}")
}

fn main() -> std::process::ExitCode {
    let outcome = match boot() {
        Ok(server::RunOutcome::Stopped) => std::process::ExitCode::SUCCESS,
        Ok(server::RunOutcome::AlreadyRunning) => {
            std::process::ExitCode::from(server::ALREADY_RUNNING_EXIT)
        }
        Err(e) => {
            diagnostic_log::boot_failure(&boot_failure_line(e));
            std::process::ExitCode::FAILURE
        }
    };
    lucidos_diagnostic_log::flush(std::time::Duration::from_secs(1));
    outcome
}

/// The login shell inside the agent sandbox, which only the engine can apply.
fn confined_shell(
    engine: Option<std::ffi::OsString>,
    shell: &std::path::Path,
) -> std::io::Result<std::process::Command> {
    let engine = engine
        .filter(|engine| !engine.is_empty())
        .ok_or_else(|| std::io::Error::other("LUCIDOS_ENGINE_BIN is not set"))?;
    let mut command = std::process::Command::new(engine);
    command
        .arg(lucidos_gateway_constants::LOGIN_SHELL_COMMAND)
        .arg(shell);
    Ok(command)
}

/// Names what confines a program that an agent can replace, and saves which
/// Docker is the owner's. The login shell may name it, so this comes after.
fn prepare_program_starts() {
    let engine = std::env::var_os("LUCIDOS_ENGINE_BIN").filter(|engine| !engine.is_empty());
    if let Some(engine) = engine {
        lucidos_home::programs::set_engine(engine.into());
    }
    lucidos_tailscale::set_starter(lucidos_home::programs::unprivileged);
    if let Err(error) = lucidos_installs::docker_setup::saved_or_first() {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] Could not save which Docker is yours: {error}"
        );
    }
}

fn boot() -> Result<server::RunOutcome, BoxError> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, rest @ ..] if command == "diagnostic-bundle" => {
            let [data] = rest else {
                return Err("expected a single diagnostic gateway data directory".into());
            };
            diagnostic_once::run(std::path::Path::new(data))?;
            return Ok(server::RunOutcome::Stopped);
        }
        [query, capability] if query == "--build-id" && capability == "--workspace-storage" => {
            diagnostic_log::probe(format_args!("workspace-storage"));
            return Ok(server::RunOutcome::Stopped);
        }
        [command, rest @ ..]
            if command == "--purge-install-data" || command == "--stop-managed-engines" =>
        {
            let [data] = rest else {
                return Err("expected a single gateway data directory".into());
            };
            prepare_program_starts();
            lucidos_gateway_storage::workspace_storage::install_maintenance(
                std::path::Path::new(data),
                command == "--purge-install-data",
                &stack::ProcessEngines,
            )?;
            return Ok(server::RunOutcome::Stopped);
        }
        _ => {}
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        diagnostic_log::probe(format_args!(
            "Lucidos {} (lucidos-gateway {})",
            LUCIDOS_RELEASE,
            env!("CARGO_PKG_VERSION"),
        ));
        return Ok(server::RunOutcome::Stopped);
    }

    if args.iter().any(|a| a == "--build-id") {
        diagnostic_log::probe(format_args!("{}", server::GATEWAY_BUILD_ID));
        return Ok(server::RunOutcome::Stopped);
    }

    let disposable = disposable::from_args(args)?;
    let inherited_lock_fd = server::take_inherited_lock_fd();
    let inherited_stamp_keys = stamp_handover::take_inherited();
    if disposable.is_none() {
        lucidos_shell_env::hydrate_login_shell_env(diagnostic_log::legacy, |shell| {
            confined_shell(std::env::var_os("LUCIDOS_ENGINE_BIN"), shell)
        });
    }

    prepare_program_starts();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_THREAD_STACK_SIZE)
        .build()?;
    rt.block_on(server::run(
        inherited_lock_fd,
        inherited_stamp_keys,
        disposable,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fatal_boot_is_one_line_the_client_can_split() {
        let line = boot_failure_line(
            "LUCIDOS_STATIC_DIR is set to /Resources/frontend but its index.html is missing",
        );
        assert_eq!(
            line,
            "[gateway] boot failed: LUCIDOS_STATIC_DIR is set to /Resources/frontend but its \
             index.html is missing"
        );
        assert!(!line.contains('"'));
        assert_eq!(line.lines().count(), 1);
    }

    #[test]
    fn the_login_shell_never_runs_outside_the_engines_sandbox() {
        let shell = std::path::Path::new("/bin/zsh");
        let command = confined_shell(Some("/opt/lucidos-engine".into()), shell).unwrap();
        assert_eq!(command.get_program(), "/opt/lucidos-engine");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [lucidos_gateway_constants::LOGIN_SHELL_COMMAND, "/bin/zsh"]
        );
        for unset in [None, Some("".into())] {
            assert!(confined_shell(unset, shell).is_err());
        }
    }

    #[test]
    fn boot_sets_process_env_before_it_starts_any_threads() {
        let source = include_str!("main.rs");
        let boot_start = source.find("fn boot()").expect("boot() exists");
        let boot_end = boot_start + source[boot_start..].find("\n}\n").expect("boot() ends");
        let boot = &source[boot_start..boot_end];
        let runtime = boot
            .find("tokio::runtime::Builder")
            .expect("boot() builds the runtime");
        let [take, take_keys, hydrate] = [
            "server::take_inherited_lock_fd();",
            "stamp_handover::take_inherited();",
            "lucidos_shell_env::hydrate_login_shell_env(",
        ]
        .map(|env_writer| {
            let at = boot
                .find(env_writer)
                .unwrap_or_else(|| panic!("boot() calls {env_writer}"));
            assert!(
                at < runtime,
                "{env_writer} writes process env, so it must run before the runtime spawns threads"
            );
            at
        });
        assert!(
            take < hydrate && take_keys < hydrate,
            "hydration spawns the login shell, which must not inherit the reload's lock or keys"
        );
    }
}

#[cfg(test)]
mod diagnostic_log_wiring_tests;
#[cfg(test)]
mod diagnostic_logging_tests;
