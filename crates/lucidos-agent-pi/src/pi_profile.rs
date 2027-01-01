//! What one pi process is started with: its profile on disk, its arguments and
//! its environment.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::pi_gate::{self, GATE_COMMAND_ENV, GATE_NONCE_ENV};
use super::pi_session_keys::{
    PiWireFamily, ANTHROPIC_ROUTE, OPENAI_COMPLETIONS_ROUTE, OPENAI_RESPONSES_ROUTE, VERTEX_ROUTE,
};
use crate::llm::claude_model::{self, ThinkingMode};
use crate::llm::model_registry::{self, ModelRegistry, RouteEntry};
use crate::llm::reasoning::supported_efforts;
use crate::llm::ProviderKind;
use crate::managed::PROFILES_DIR;
use crate::models::{pi_model_options_for, pi_pinned_model_option_for};
use crate::paths::PI_SESSIONS_SUBPATH;
use lucidos_local_token::client::LOOPBACK_HOST;

/// INVARIANT: The same switches `scripts/pi-contract/pi-rpc.mjs` starts pi with. They
/// stop pi loading anything from the project, the home folder or the network.
pub(super) const LOCKDOWN_ARGS: [&str; 9] = [
    "--mode",
    "rpc",
    "--no-approve",
    "--no-extensions",
    "--no-mcp",
    "--no-skills",
    "--no-prompt-templates",
    "--no-themes",
    "--offline",
];

/// Turns every tool off, pi's own and the gate extension's.
const NO_TOOLS_ARG: &str = "--no-tools";

/// pi's name for the built-in Vertex provider whose calls the engine's model route takes.
#[cfg(test)]
pub(super) const PROVIDER: &str = PiWireFamily::Vertex.pi_provider_id();

const CREDENTIAL_FILE: &str = "auth.json";

const SESSIONS_DIR: &str = "sessions";

/// Where a thread's state folder keeps the folders of its side questions' copies.
const COPIES_DIR: &str = "copies";

/// Environment variables pi could take a provider credential, project, or endpoint from.
///
/// INVARIANT: Every model call pi makes must go through the engine's loopback routes
/// (ADR 0831, ADR 0836). No provider token or endpoint may leak into pi's environment.
const PROVIDER_ENV_PREFIXES: [&str; 7] = [
    "GOOGLE_",
    "GEMINI_",
    "VERTEX_",
    "ANTHROPIC_",
    "OPENAI_",
    "OPENROUTER_",
    "XAI_",
];
const PROVIDER_ENV_NAMES: [&str; 2] = ["GCLOUD_PROJECT", "COPILOT_GITHUB_TOKEN"];

const NO_PROXY_NAMES: [&str; 2] = ["NO_PROXY", "no_proxy"];

pub(super) struct ProfileInputs<'a> {
    /// The managed pi folder, which the agent sandbox keeps read-only.
    pub managed_root: &'a Path,
    pub workspace: &'a Path,
    pub thread_id: Uuid,
    /// A side question's copy, which gets folders of its own beside its session's.
    pub copy: Option<Uuid>,
    /// Review sub-threads place writable session and scratch state inside their
    /// private review tempdir so `StrictReview` needs no workspace write grant.
    pub state_dir_override: Option<&'a Path>,
    /// The API v1 origin of the engine (e.g. `http://127.0.0.1:4100/api/v1`).
    pub api_v1_origin: &'a str,
    pub key: &'a str,
    pub system_prompt: Option<&'a str>,
    /// Live model registry, required so every custom provider model entry carries
    /// its real `contextWindow` instead of falling back to a hardcoded default.
    pub model_registry: &'a ModelRegistry,
    pub configured_providers: &'a [ProviderKind],
    pub pinned_model: Option<&'a str>,
}

pub(super) struct PiProfile {
    /// The folder in the managed pi folder that holds this profile.
    pub dir: PathBuf,
    /// The folder in the workspace that pi writes its sessions and scratch files in.
    pub state_dir: PathBuf,
    pub agent_dir: PathBuf,
    pub session_dir: PathBuf,
    pub gate_path: PathBuf,
    pub system_prompt: Option<PathBuf>,
}

/// Write the profile for one spawn. Every file is written again, so nothing a
/// past session left decides what this one loads.
pub(super) fn write_profile(inputs: &ProfileInputs<'_>) -> io::Result<PiProfile> {
    let thread = inputs.thread_id.to_string();
    let profile = inputs
        .managed_root
        .join(PROFILES_DIR)
        .join(match inputs.copy {
            Some(copy) => format!("{thread}.{copy}"),
            None => thread.clone(),
        });
    let agent_dir = profile.join("agent");
    std::fs::create_dir_all(&agent_dir)?;

    let base = inputs.api_v1_origin.trim_end_matches('/');
    let mut options =
        pi_model_options_for(inputs.model_registry, inputs.configured_providers).to_vec();
    if let Some(id) = inputs
        .pinned_model
        .filter(|id| !options.iter().any(|row| row.value == *id))
    {
        if let Some(row) =
            pi_pinned_model_option_for(inputs.model_registry, inputs.configured_providers, id)
        {
            options.push(row);
        }
    }
    let models = json!({
        "providers": {
            PiWireFamily::Vertex.pi_provider_id(): {
                "baseUrl": format!("{base}{VERTEX_ROUTE}"),
                "api": "google-vertex",
                "apiKey": inputs.key,
                "models": custom_models_for(
                    PiWireFamily::Vertex,
                    inputs.model_registry,
                    inputs.configured_providers,
                    &options,
                ),
            },
            PiWireFamily::Anthropic.pi_provider_id(): {
                "baseUrl": format!("{base}{ANTHROPIC_ROUTE}"),
                "api": "anthropic-messages",
                "apiKey": inputs.key,
                "models": custom_models_for(
                    PiWireFamily::Anthropic,
                    inputs.model_registry,
                    inputs.configured_providers,
                    &options,
                ),
            },
            PiWireFamily::OpenAiResponses.pi_provider_id(): {
                "baseUrl": format!("{base}{OPENAI_RESPONSES_ROUTE}"),
                "api": "openai-responses",
                "apiKey": inputs.key,
                "models": custom_models_for(
                    PiWireFamily::OpenAiResponses,
                    inputs.model_registry,
                    inputs.configured_providers,
                    &options,
                ),
            },
            PiWireFamily::OpenAiCompletions.pi_provider_id(): {
                "baseUrl": format!("{base}{OPENAI_COMPLETIONS_ROUTE}"),
                "api": "openai-completions",
                "apiKey": inputs.key,
                "models": custom_models_for(
                    PiWireFamily::OpenAiCompletions,
                    inputs.model_registry,
                    inputs.configured_providers,
                    &options,
                ),
            },
        }
    });
    write_private(
        &agent_dir.join("models.json"),
        models.to_string().as_bytes(),
    )?;

    let state = match inputs.state_dir_override {
        Some(override_dir) => real_dir(&override_dir.canonicalize()?)?,
        None => {
            let state = real_dir(&inputs.workspace.join(PI_SESSIONS_SUBPATH))?;
            let mut state = real_dir(&state.join(&thread))?;
            if let Some(copy) = inputs.copy {
                state = real_dir(&state.join(COPIES_DIR))?;
                state = real_dir(&state.join(copy.to_string()))?;
            }
            state
        }
    };
    let session_dir = real_dir(&state.join(SESSIONS_DIR))?;
    let scratch = real_dir(&state.join("scratch"))?;
    // INVARIANT: pi locks its credential file, so the file must sit in a folder pi can
    // write. The agent can write there too, so it is emptied before every spawn.
    let credentials = scratch.join(CREDENTIAL_FILE);
    write_private(&credentials, b"{}")?;
    let link = agent_dir.join(CREDENTIAL_FILE);
    remove_if_present(&link)?;
    symlink(&credentials, &link)?;

    let system_prompt_path = profile.join("system-prompt.md");
    let system_prompt = match inputs.system_prompt {
        Some(text) => {
            write_private(&system_prompt_path, text.as_bytes())?;
            Some(system_prompt_path)
        }
        None => {
            remove_if_present(&system_prompt_path)?;
            None
        }
    };

    Ok(PiProfile {
        gate_path: pi_gate::write_gate_extension(&profile)?,
        dir: profile,
        state_dir: state,
        agent_dir,
        session_dir,
        system_prompt,
    })
}

/// The configured route that serves `model` in `family`: the primary route when
/// it is in that family, else the first configured route that is.
fn resolved_family_route(
    family: PiWireFamily,
    model_registry: &ModelRegistry,
    configured_providers: &[ProviderKind],
    model: &str,
) -> Option<RouteEntry> {
    if let Ok(primary) = model_registry::resolve_route(model_registry, model, None, |p| {
        configured_providers.contains(&p)
    }) {
        if PiWireFamily::for_provider_model(primary.provider, &primary.wire_id) == family {
            return Some(primary);
        }
    }
    model_registry::routing_for(model_registry, model).and_then(|entry| {
        if entry.preferred.is_some() {
            return None;
        }
        entry
            .routes
            .iter()
            .find(|candidate| {
                crate::models::matches_model(&entry, model, candidate.provider, &candidate.wire_id)
                    && configured_providers.contains(&candidate.provider)
                    && PiWireFamily::for_provider_model(candidate.provider, &candidate.wire_id)
                        == family
            })
            .cloned()
    })
}

/// Build the `models` array written to `models.json` for a custom loopback provider.
///
/// INVARIANT: Adaptive-thinking Claude models (`claude_model::ADAPTIVE_THINKING_MODELS`)
/// reject `thinking: { type: "enabled", budget_tokens }` on Anthropic Messages.
/// pi defaults custom `anthropic-messages` models to that legacy format unless
/// `compat.forceAdaptiveThinking` is set. `xhigh` is opt-in in pi and is clamped
/// to `high` unless declared in `thinkingLevelMap`; only routes whose active
/// `(family, model)` route supports `xhigh` opt it in.
/// INVARIANT: `contextWindow` must come from [`model_registry::context_window_for`]
/// (or an explicit per-option override), never a hardcoded fallback. Pi auto-compacts
/// at `contextWindow - reserveTokens` (default 16,384), so a hardcoded 200k default
/// compacts 1M-window models at ~184k (~18% of their real window).
fn custom_models_for(
    family: PiWireFamily,
    model_registry: &ModelRegistry,
    configured_providers: &[ProviderKind],
    options: &[crate::llm::coding_agent_models::CcMenuOption],
) -> Vec<Value> {
    options
        .iter()
        .filter(|opt| {
            if family != PiWireFamily::Vertex {
                return true;
            }
            model_registry::routing_for(model_registry, &opt.value).is_some_and(|routing| {
                routing.routes.iter().any(|r| {
                    r.provider == ProviderKind::Vertex
                        && routing.preferred.is_none_or(|p| p == r.provider)
                        && crate::models::matches_model(
                            &routing, &opt.value, r.provider, &r.wire_id,
                        )
                        && PiWireFamily::for_provider_model(r.provider, &r.wire_id)
                            == PiWireFamily::Vertex
                })
            })
        })
        .map(|opt| {
            let adaptive_mode = if family == PiWireFamily::Anthropic {
                claude_model::thinking_mode(&opt.value)
            } else {
                None
            };
            let max_tokens = if family == PiWireFamily::Anthropic {
                claude_model::adaptive_max_output_tokens(&opt.value).unwrap_or(16_384)
            } else {
                model_registry::unified_output_limit(&opt.value)
                    .and_then(|limit| u32::try_from(limit).ok())
                    .unwrap_or(16_384)
            };
            let context_window = opt.context_window.unwrap_or_else(|| {
                model_registry::context_window_for(model_registry, &opt.value, None, |provider| {
                    configured_providers.contains(&provider)
                })
            });

            let mut entry = Map::new();
            entry.insert("id".into(), Value::String(opt.value.clone()));
            entry.insert("name".into(), Value::String(opt.label.clone()));
            entry.insert("reasoning".into(), Value::Bool(true));
            entry.insert("input".into(), json!(["text", "image"]));
            entry.insert("contextWindow".into(), json!(context_window));
            entry.insert("maxTokens".into(), json!(max_tokens));

            let route_supports_xhigh =
                resolved_family_route(family, model_registry, configured_providers, &opt.value)
                    .is_some_and(|route| {
                        supported_efforts(route.provider, &route.wire_id).contains(&"xhigh")
                    });

            let mut thinking_map = Map::new();
            if adaptive_mode == Some(ThinkingMode::AlwaysOn)
                || (family == PiWireFamily::Vertex
                    && crate::llm::reasoning::always_reasons(&opt.value))
            {
                thinking_map.insert("off".into(), Value::Null);
                thinking_map.insert("minimal".into(), Value::Null);
            }
            if route_supports_xhigh {
                thinking_map.insert("xhigh".into(), Value::String("xhigh".into()));
            }
            if !thinking_map.is_empty() {
                entry.insert("thinkingLevelMap".into(), Value::Object(thinking_map));
            }

            if adaptive_mode.is_some() {
                entry.insert(
                    "compat".into(),
                    json!({
                        "forceAdaptiveThinking": true,
                        "supportsTemperature": false,
                    }),
                );
            }

            Value::Object(entry)
        })
        .collect()
}

/// The file pi keeps a thread's session in, which a side question's copy forks.
/// pi names it `<time>_<session id>.jsonl`, and its time holds no underscore.
pub(super) fn session_file(
    workspace: &Path,
    thread_id: Uuid,
    session_id: &str,
) -> io::Result<Option<PathBuf>> {
    let sessions = workspace
        .join(PI_SESSIONS_SUBPATH)
        .join(thread_id.to_string())
        .join(SESSIONS_DIR);
    let wanted = format!("{session_id}.jsonl");
    for entry in std::fs::read_dir(sessions)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().split_once('_').map(|(_, id)| id) == Some(wanted.as_str()) {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

impl PiProfile {
    /// Delete a copy's profile and state. Both were created for it alone.
    pub(super) fn remove(&self) {
        for dir in [&self.dir, &self.state_dir] {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                crate::log_legacy!("[Pi] Could not remove {}: {e}", dir.display());
            }
        }
    }
}

/// INVARIANT: The agent can write under [`PI_SESSIONS_SUBPATH`], so it can plant a link
/// there. The engine writes outside the sandbox and must never follow one.
fn real_dir(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => return Ok(path.to_path_buf()),
        Ok(_) => std::fs::remove_file(path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir(path)?;
    Ok(path.to_path_buf())
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Replace `path` with a new file only its owner can read. A link at `path` is
/// removed, never followed.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    remove_if_present(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::other("Pi needs a platform with symbolic links"))
}

/// Which session a pi process opens.
#[derive(Clone, Copy)]
pub(super) enum SessionArgs<'a> {
    /// The thread's own session.
    Own {
        resume_session_id: Option<&'a str>,
        /// The worktree's skills. `LOCKDOWN_ARGS` turns every other skill source off.
        skills_dir: Option<&'a Path>,
    },
    /// A copy of the session file `source`, with every tool off.
    ///
    /// INVARIANT: pi writes the copy into its own session folder and only reads `source`.
    Copy { source: &'a Path },
}

pub(super) struct ArgvInputs<'a> {
    pub profile: &'a PiProfile,
    pub wire_family: PiWireFamily,
    pub model: &'a str,
    pub reasoning_effort: Option<&'a str>,
    pub session: SessionArgs<'a>,
    pub read_only_review: bool,
}

pub(super) fn argv(inputs: &ArgvInputs<'_>) -> Vec<OsString> {
    let profile = inputs.profile;
    let mut argv: Vec<OsString> = LOCKDOWN_ARGS.iter().map(OsString::from).collect();
    let mut flag = |name: &str, value: &OsStr| {
        argv.push(name.into());
        argv.push(value.to_os_string());
    };
    flag("--agent-dir", profile.agent_dir.as_os_str());
    flag("--session-dir", profile.session_dir.as_os_str());
    flag("--extension", profile.gate_path.as_os_str());
    if let SessionArgs::Own {
        skills_dir: Some(dir),
        ..
    } = inputs.session
    {
        flag("--skill", dir.as_os_str());
    }
    flag(
        "--model",
        OsStr::new(&format!(
            "{}/{}",
            inputs.wire_family.pi_provider_id(),
            inputs.model
        )),
    );
    if let Some(effort) = inputs.reasoning_effort {
        flag("--thinking", OsStr::new(effort));
    }
    if inputs.read_only_review && matches!(inputs.session, SessionArgs::Own { .. }) {
        // INVARIANT: Only list tools known to `lucidos-pi-tools::PiTool` (`lucidos pi-gate`
        // denies unknown tools). Dropping `edit` and `write` keeps the Pi session read-only
        // while keeping `submit_review_verdict` active for schema-validated verdicts.
        let tools = format!("read,bash,{}", lucidos_pi_tools::SUBMIT_REVIEW_VERDICT_TOOL);
        flag("--tools", OsStr::new(&tools));
    }
    if let Some(path) = &profile.system_prompt {
        flag("--append-system-prompt", path.as_os_str());
    }
    match inputs.session {
        SessionArgs::Own {
            resume_session_id: Some(session_id),
            ..
        } => flag("--session-id", OsStr::new(session_id)),
        SessionArgs::Own { .. } => {}
        SessionArgs::Copy { source } => {
            flag("--fork", source.as_os_str());
            argv.push(NO_TOOLS_ARG.into());
        }
    }
    argv
}

fn names_a_provider_setting(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    PROVIDER_ENV_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || PROVIDER_ENV_NAMES.contains(&name.as_ref())
}

pub(super) struct PiEnv {
    pub set: Vec<(OsString, OsString)>,
    pub removed: Vec<OsString>,
}

/// The environment of one pi process, from the Lucidos session environment
/// (`set`, `removed`) and what the engine itself would pass down (`inherited`).
///
/// INVARIANT: pi must reach a model only through the engine's routes. Any provider
/// credential or endpoint variable would let it bypass the route, so none passes.
pub(super) fn pi_env(
    mut env: PiEnv,
    inherited: &[(OsString, OsString)],
    gate_command: &str,
    nonce: &str,
    read_only_review: bool,
) -> PiEnv {
    let named = env
        .set
        .iter()
        .chain(inherited)
        .map(|(name, _)| name)
        .filter(|name| names_a_provider_setting(name));
    for name in named {
        if !env.removed.contains(name) {
            env.removed.push(name.clone());
        }
    }
    env.set.retain(|(name, _)| !names_a_provider_setting(name));

    let mut hosts: Vec<String> = Vec::new();
    for name in NO_PROXY_NAMES {
        let value = env
            .set
            .iter()
            .chain(inherited)
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        for host in value.split(',').map(str::trim).filter(|h| !h.is_empty()) {
            if !hosts.iter().any(|known| known == host) {
                hosts.push(host.to_string());
            }
        }
    }
    if !hosts.iter().any(|known| known == LOOPBACK_HOST) {
        hosts.push(LOOPBACK_HOST.to_string());
    }
    let no_proxy = hosts.join(",");

    let mut put = |name: &str, value: &str| {
        env.set.retain(|(key, _)| key != name);
        env.set.push((name.into(), value.into()));
    };
    for name in NO_PROXY_NAMES {
        put(name, &no_proxy);
    }
    put("PI_OFFLINE", "1");
    put(GATE_COMMAND_ENV, gate_command);
    put(GATE_NONCE_ENV, nonce);
    if read_only_review {
        put(lucidos_pi_tools::READ_ONLY_REVIEW_ENV, "1");
    } else {
        env.set
            .retain(|(key, _)| key != lucidos_pi_tools::READ_ONLY_REVIEW_ENV);
        let review_env = OsString::from(lucidos_pi_tools::READ_ONLY_REVIEW_ENV);
        if !env.removed.contains(&review_env) {
            env.removed.push(review_env);
        }
    }
    env
}

#[cfg(test)]
#[path = "pi_tests/profile.rs"]
mod tests;
