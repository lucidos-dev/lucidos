//! Live Copilot model and Fusion-tier entitlement discovery via `models.list`
//! (ADR 0881).
//!
//! INVARIANT: Once discovery succeeds, the picker exposes ONLY entitled Fusion
//! tiers (`auto.tiers[].status.enabled && pickerVisible != false`) and servable
//! single models (excluding `utility: true` and `policy.state == disabled`).
//! Unentitled Fusion tiers are refused loudly without silent downgrade.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use copilot_sdk::rpc::{AutoTierDescriptor, Model, ModelList, ModelPolicyState, ModelsListRequest};
use copilot_sdk::{Client, ClientMode};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{load_copilot_auth, CopilotAuth};
use crate::core::preference_catalog::CODING_AGENT_EFFORTS;
use crate::llm::coding_agent_models::{AccountPin, CcMenuOption};
use crate::llm::github_copilot::DEFAULT_GITHUB_DOMAIN;
use crate::llm::model_registry::ModelRegistry;
use crate::log_legacy;
use crate::managed;
use crate::models::{sdk_id, FUSION_EFFORTS, FUSION_MODEL_ID};
use crate::profile::{build_spawn_command, CopilotProfile};
use crate::runtime::agent_runtime::SpawnArgs;
use crate::runtime::spawn_env::{
    graceful_kill_child_process_group, spawn_below_engine, StderrTail, GROUP_TEARDOWN_GRACE,
};

pub const CACHE_TTL: chrono::Duration = chrono::Duration::hours(24);
pub const RETRY_AFTER_FAILURE: chrono::Duration = chrono::Duration::hours(1);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredCopilotModel {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_effort: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_reasoning_efforts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisabledFusionTier {
    /// Wire effort value (`medium`, `high`, `max`).
    pub effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotModelCache {
    pub copilot_version: Option<String>,
    #[serde(default)]
    pub account_key: Option<String>,
    pub discovered_at: DateTime<Utc>,
    /// Entitled Fusion tiers as Lucidos effort wire values (`medium`, `high`, `max`).
    pub fusion_tiers: Vec<String>,
    #[serde(default)]
    pub disabled_fusion_tiers: Vec<DisabledFusionTier>,
    pub models: Vec<DiscoveredCopilotModel>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotModelRefusals {
    pub copilot_version: Option<String>,
    pub account: Option<AccountPin>,
    pub models: Vec<String>,
    #[serde(default)]
    pub told: Vec<String>,
}

impl CopilotModelRefusals {
    pub fn refuse(
        &mut self,
        model: &str,
        copilot_version: Option<&str>,
        account: Option<&AccountPin>,
    ) -> bool {
        if self.copilot_version.as_deref() != copilot_version || self.account.as_ref() != account {
            *self = Self {
                copilot_version: copilot_version.map(str::to_string),
                account: account.cloned(),
                ..Self::default()
            };
        }
        if self.holds(model) {
            return false;
        }
        self.models.push(model.to_string());
        true
    }

    pub fn holds(&self, model: &str) -> bool {
        self.models.iter().any(|r| r == model)
    }

    pub fn forget(&mut self, model: &str) -> bool {
        let before = self.models.len();
        self.models.retain(|r| r != model);
        self.told.retain(|r| r != model);
        self.models.len() != before
    }

    pub fn untold(&self, model: &str) -> bool {
        self.holds(model) && !self.told.iter().any(|r| r == model)
    }

    pub fn tell(&mut self, model: &str) -> bool {
        if !self.untold(model) {
            return false;
        }
        self.told.push(model.to_string());
        true
    }

    pub fn hold_for(&self, copilot_version: Option<&str>) -> bool {
        self.copilot_version.is_some() && self.copilot_version.as_deref() == copilot_version
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provenance {
    pub source: ModelsSource,
    pub discovered_at: Option<DateTime<Utc>>,
    pub copilot_version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelsSource {
    Discovered,
    Fallback,
}

/// Non-secret account fingerprint derived from `github_copilot_accounts` so
/// switching GitHub logins or enterprise hosts invalidates cached entitlements.
pub fn account_key(auth: &CopilotAuth) -> String {
    let host = auth
        .enterprise_domain
        .as_deref()
        .unwrap_or(DEFAULT_GITHUB_DOMAIN);
    let login = auth
        .github_login
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    format!("{host}:{login}")
}

/// Map a CAPI `AutoTierDescriptor` onto a Lucidos Fusion effort wire value
/// (`medium` = Standard, `high` = High, `max` = Max).
pub fn fusion_effort_for_descriptor(desc: &AutoTierDescriptor) -> Option<&'static str> {
    if let Some(ref ft) = desc.fusion_tier {
        return match ft.trim().to_ascii_lowercase().as_str() {
            "standard" => Some("medium"),
            "high" => Some("high"),
            "max" => Some("max"),
            _ => None,
        };
    }
    if desc.r#type.eq_ignore_ascii_case("fusion") {
        return match desc.id.trim().to_ascii_lowercase().as_str() {
            "standard" | "hydrafusion-standard" | "fusion-standard" => Some("medium"),
            "high" | "hydrafusion" | "fusion-high" => Some("high"),
            "max" | "hydrafusion-max" | "fusion-max" => Some("max"),
            _ => None,
        };
    }
    None
}

/// Human-readable Fusion tier label for refusal errors.
pub fn fusion_tier_display_name(effort: &str) -> &str {
    match effort {
        "medium" | "standard" => "Standard",
        "high" => "High",
        "max" => "Max",
        other => other,
    }
}

/// Parse a live `models.list` response into a cacheable entitlement snapshot.
pub fn parse_model_list(
    list: &ModelList,
    copilot_version: Option<String>,
    account_key: Option<String>,
    now: DateTime<Utc>,
) -> Result<CopilotModelCache, String> {
    let mut entitled_tiers: Vec<String> = Vec::new();
    let mut disabled_tiers: Vec<DisabledFusionTier> = Vec::new();

    if let Some(ref auto) = list.auto {
        for tier in &auto.tiers {
            let Some(effort) = fusion_effort_for_descriptor(tier) else {
                continue;
            };
            let visible = tier.status.picker_visible.unwrap_or(true);
            if tier.status.enabled && visible {
                if !entitled_tiers.iter().any(|t| t == effort) {
                    entitled_tiers.push(effort.to_string());
                }
            } else if !disabled_tiers.iter().any(|d| d.effort == effort) {
                disabled_tiers.push(DisabledFusionTier {
                    effort: effort.to_string(),
                    reason: tier.status.reason.clone(),
                    message: tier.status.message.clone(),
                });
            }
        }
    }

    // Preserve canonical tier order: Standard (medium), High (high), Max (max).
    entitled_tiers.sort_by_key(|t| {
        FUSION_EFFORTS
            .iter()
            .position(|k| *k == t.as_str())
            .unwrap_or(usize::MAX)
    });

    let models: Vec<DiscoveredCopilotModel> = list
        .models
        .iter()
        .filter(|m| is_servable_single_model(m))
        .map(discovered_model_from_rpc)
        .collect();

    let has_explicit_denials = !disabled_tiers.is_empty()
        || list.models.iter().any(|m| {
            m.policy
                .as_ref()
                .is_some_and(|p| p.state == ModelPolicyState::Disabled)
        });
    if entitled_tiers.is_empty() && models.is_empty() && !has_explicit_denials {
        return Err("Copilot models.list returned no servable models or Fusion tiers".to_string());
    }

    Ok(CopilotModelCache {
        copilot_version,
        account_key,
        discovered_at: now,
        fusion_tiers: entitled_tiers,
        disabled_fusion_tiers: disabled_tiers,
        models,
    })
}

fn is_servable_single_model(m: &Model) -> bool {
    let id = m.id.trim();
    if id.is_empty() || id.eq_ignore_ascii_case("auto") || id.eq_ignore_ascii_case(FUSION_MODEL_ID)
    {
        return false;
    }
    if m.utility == Some(true) {
        return false;
    }
    if m.policy
        .as_ref()
        .is_some_and(|p| p.state == ModelPolicyState::Disabled)
    {
        return false;
    }
    true
}

fn discovered_model_from_rpc(m: &Model) -> DiscoveredCopilotModel {
    let context_window = m
        .capabilities
        .limits
        .as_ref()
        .and_then(|l| l.max_context_window_tokens)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0);
    let supports_reasoning_effort = m
        .capabilities
        .supports
        .as_ref()
        .and_then(|s| s.reasoning_effort);
    let supported_reasoning_efforts = m.supported_reasoning_efforts.as_ref().map(|efforts| {
        efforts
            .iter()
            .filter(|e| CODING_AGENT_EFFORTS.contains(&e.as_str()))
            .cloned()
            .collect::<Vec<_>>()
    });
    let default_reasoning_effort = m
        .default_reasoning_effort
        .as_deref()
        .filter(|e| CODING_AGENT_EFFORTS.contains(e))
        .map(str::to_string);

    DiscoveredCopilotModel {
        id: m.id.trim().to_string(),
        name: if m.name.trim().is_empty() {
            m.id.trim().to_string()
        } else {
            m.name.trim().to_string()
        },
        context_window,
        supports_reasoning_effort,
        supported_reasoning_efforts,
        default_reasoning_effort,
    }
}

/// INVARIANT: Discovery can narrow the live registry but cannot add withdrawn models.
pub(crate) fn offered_list(
    cache: &CopilotModelCache,
    registry: &ModelRegistry,
    curated: Vec<CcMenuOption>,
) -> Arc<[CcMenuOption]> {
    curated
        .into_iter()
        .filter_map(|mut row| {
            if row.value == FUSION_MODEL_ID {
                row.default_effort = cache.fusion_tiers.first().cloned();
                row.reasoning_efforts = Some(cache.fusion_tiers.clone());
                return row.default_effort.is_some().then_some(row);
            }
            let wire = sdk_id(registry, &row.value);
            let discovered = cache
                .models
                .iter()
                .find(|d| d.id == row.value || Some(d.id.as_str()) == wire.as_deref())?;
            Some(overlay(row, discovered))
        })
        .collect()
}

pub(crate) fn overlay(mut row: CcMenuOption, model: &DiscoveredCopilotModel) -> CcMenuOption {
    row.context_window = model.context_window.or(row.context_window);
    row.reasoning_efforts = match model.supports_reasoning_effort {
        Some(false) => Some(Vec::new()),
        _ => model
            .supported_reasoning_efforts
            .clone()
            .or(row.reasoning_efforts),
    };
    row.default_effort = model
        .default_reasoning_effort
        .clone()
        .or(row.default_effort)
        .filter(|effort| {
            row.reasoning_efforts
                .as_ref()
                .is_none_or(|tiers| tiers.contains(effort))
        });
    row
}

/// INVARIANT: A known entitlement gap is a refusal, never a quiet downgrade.
pub fn fusion_tier_entitlement_error_for_cache(
    cache: &CopilotModelCache,
    requested_effort: &str,
) -> Option<String> {
    if cache.fusion_tiers.iter().any(|t| t == requested_effort) {
        return None;
    }
    let tier_label = fusion_tier_display_name(requested_effort);
    let detail = cache
        .disabled_fusion_tiers
        .iter()
        .find(|d| d.effort == requested_effort)
        .and_then(|d| {
            d.message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| d.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        });
    let available = if cache.fusion_tiers.is_empty() {
        "No Copilot Fusion tiers are enabled for this GitHub Copilot account.".to_string()
    } else {
        let names: Vec<&str> = cache
            .fusion_tiers
            .iter()
            .map(|t| fusion_tier_display_name(t))
            .collect();
        format!("Available tiers for this account: {}.", names.join(", "))
    };
    Some(match detail {
        Some(msg) => format!(
            "Copilot Fusion {tier_label} is not available for your GitHub Copilot account ({msg}). {available}"
        ),
        None => format!(
            "Copilot Fusion {tier_label} is not enabled for your GitHub Copilot account. {available}"
        ),
    })
}

pub fn needs_refresh(
    cache: Option<&CopilotModelCache>,
    last_failure: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    reported_version: Option<&str>,
    reported_account_key: Option<&str>,
) -> bool {
    if last_failure.is_some_and(|failed| now - failed < RETRY_AFTER_FAILURE) {
        return false;
    }
    let Some(cache) = cache else { return true };
    if now - cache.discovered_at > CACHE_TTL {
        return true;
    }
    if reported_account_key.is_some_and(|live| cache.account_key.as_deref() != Some(live)) {
        return true;
    }
    match (reported_version, cache.copilot_version.as_deref()) {
        (Some(reported), Some(probed)) => reported != probed,
        _ => false,
    }
}

pub fn cache_path(workspace_path: &Path) -> PathBuf {
    workspace_path.join(".lucidos/copilot-models.json")
}

pub fn load_cache(workspace_path: &Path) -> Option<CopilotModelCache> {
    let path = cache_path(workspace_path);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            log_legacy!(
                "[CopilotModels] ignoring unreadable {}: {e}",
                path.display()
            );
            return None;
        }
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| {
            log_legacy!(
                "[CopilotModels] ignoring unreadable {}: {e}",
                path.display()
            )
        })
        .ok()
}

pub fn save_cache(
    workspace_path: &Path,
    cache: &CopilotModelCache,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    crate::core::write_json_atomic(&cache_path(workspace_path), cache)
}

pub fn refusals_path(workspace_path: &Path) -> PathBuf {
    workspace_path.join(".lucidos/copilot-refused-models.json")
}

pub fn load_refusals(workspace_path: &Path) -> CopilotModelRefusals {
    let path = refusals_path(workspace_path);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| {
                log_legacy!(
                    "[CopilotModels] ignoring unreadable {}: {e}",
                    path.display()
                )
            })
            .unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CopilotModelRefusals::default(),
        Err(e) => {
            log_legacy!(
                "[CopilotModels] ignoring unreadable {}: {e}",
                path.display()
            );
            CopilotModelRefusals::default()
        }
    }
}

fn save_refusals(workspace_path: &Path, refusals: &CopilotModelRefusals) {
    if let Err(e) = crate::core::write_json_atomic(&refusals_path(workspace_path), refusals) {
        log_legacy!("[CopilotModels] Could not save refused models: {e}");
    }
}

struct Discovery {
    cache: Option<Arc<CopilotModelCache>>,
    refusals: CopilotModelRefusals,
    error: Option<String>,
    last_failure: Option<DateTime<Utc>>,
    probing: bool,
}

impl Discovery {
    const fn new() -> Self {
        Self {
            cache: None,
            refusals: CopilotModelRefusals {
                copilot_version: None,
                account: None,
                models: Vec::new(),
                told: Vec::new(),
            },
            error: None,
            last_failure: None,
            probing: false,
        }
    }

    fn clear_refusals(&mut self) -> bool {
        if self.refusals.models.is_empty() {
            return false;
        }
        self.refusals = CopilotModelRefusals::default();
        true
    }

    fn install(&mut self, cache: CopilotModelCache) -> bool {
        let stale = !self.refusals.hold_for(cache.copilot_version.as_deref());
        self.cache = Some(Arc::new(cache));
        self.error = None;
        self.last_failure = None;
        stale && self.clear_refusals()
    }

    fn refuse(
        &mut self,
        model: &str,
        copilot_version: Option<&str>,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) -> bool {
        session == live && self.refusals.refuse(model, copilot_version, live)
    }

    fn serve(
        &mut self,
        model: &str,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) -> bool {
        session == live && self.refusals.forget(model)
    }

    fn observe_live_account(&mut self, live: Option<&AccountPin>) -> bool {
        self.refusals.account.as_ref() != live && self.clear_refusals()
    }
}

static DISCOVERY: RwLock<Discovery> = RwLock::new(Discovery::new());

fn read() -> std::sync::RwLockReadGuard<'static, Discovery> {
    DISCOVERY.read().unwrap_or_else(|e| e.into_inner())
}

fn write() -> std::sync::RwLockWriteGuard<'static, Discovery> {
    DISCOVERY.write().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn snapshot() -> Option<Arc<CopilotModelCache>> {
    read().cache.clone()
}

pub fn is_refused(model: &str) -> bool {
    read().refusals.holds(model)
}

pub fn refusal_untold(model: &str) -> bool {
    read().refusals.untold(model)
}

pub fn record_refusal_told(workspace_path: &Path, model: &str) -> bool {
    let mut state = write();
    if !state.refusals.tell(model) {
        return false;
    }
    let snapshot = state.refusals.clone();
    drop(state);
    save_refusals(workspace_path, &snapshot);
    true
}

pub fn load(workspace_path: &Path) {
    let cache = load_cache(workspace_path);
    let refusals = load_refusals(workspace_path);
    let mut state = write();
    state.cache = cache.map(Arc::new);
    state.refusals = refusals;
}

pub fn install(workspace_path: &Path, cache: CopilotModelCache) {
    let mut state = write();
    let cleared = state.install(cache);
    let snapshot = cleared.then(|| state.refusals.clone());
    drop(state);
    if let Some(refusals) = snapshot {
        save_refusals(workspace_path, &refusals);
    }
}

pub fn record_error(message: String) {
    let mut state = write();
    state.error = Some(message);
    state.last_failure = Some(Utc::now());
}

pub fn record_refusal(
    workspace_path: &Path,
    model: &str,
    copilot_version: Option<&str>,
    session: Option<&AccountPin>,
    live: Option<&AccountPin>,
) -> bool {
    let mut state = write();
    if !state.refuse(model, copilot_version, session, live) {
        return false;
    }
    let snapshot = state.refusals.clone();
    drop(state);
    save_refusals(workspace_path, &snapshot);
    true
}

pub fn record_served(
    workspace_path: &Path,
    model: &str,
    session: Option<&AccountPin>,
    live: Option<&AccountPin>,
) -> bool {
    let mut state = write();
    if !state.serve(model, session, live) {
        return false;
    }
    let snapshot = state.refusals.clone();
    drop(state);
    save_refusals(workspace_path, &snapshot);
    true
}

pub fn observe_live_account(workspace_path: &Path, live: Option<&AccountPin>) {
    let mut state = write();
    if !state.observe_live_account(live) {
        return;
    }
    let snapshot = state.refusals.clone();
    drop(state);
    save_refusals(workspace_path, &snapshot);
}

pub fn provenance() -> Provenance {
    let state = read();
    match state.cache.as_ref() {
        Some(cache) => Provenance {
            source: ModelsSource::Discovered,
            discovered_at: Some(cache.discovered_at),
            copilot_version: cache.copilot_version.clone(),
            error: state.error.clone(),
        },
        None => Provenance {
            source: ModelsSource::Fallback,
            discovered_at: None,
            copilot_version: None,
            error: state.error.clone(),
        },
    }
}

pub struct RefreshSlot;

impl Drop for RefreshSlot {
    fn drop(&mut self) {
        write().probing = false;
    }
}

pub fn claim_refresh(
    reported_version: Option<&str>,
    reported_account_key: Option<&str>,
) -> Option<RefreshSlot> {
    let mut state = write();
    if state.probing {
        return None;
    }
    if !needs_refresh(
        state.cache.as_deref(),
        state.last_failure,
        Utc::now(),
        reported_version,
        reported_account_key,
    ) {
        return None;
    }
    state.probing = true;
    Some(RefreshSlot)
}

#[cfg(test)]
pub fn reset_for_tests() {
    let mut state = write();
    *state = Discovery::new();
}

struct ProbeProfileGuard(CopilotProfile);

impl Drop for ProbeProfileGuard {
    fn drop(&mut self) {
        self.0.remove_profile_dir();
    }
}

/// Probe the installed Copilot binary for live models and Fusion-tier
/// entitlements using `models.list_with_params`.
///
/// INVARIANT: Resolves the binary on disk and delivers the OAuth token solely over stdio JSON-RPC.
pub async fn probe_copilot_models(
    pool: &PgPool,
    args: SpawnArgs<'_>,
) -> Result<CopilotModelCache, Box<dyn std::error::Error + Send + Sync>> {
    probe_copilot_models_in_root(pool, args, None).await
}

pub(crate) async fn probe_copilot_models_in_root(
    pool: &PgPool,
    args: SpawnArgs<'_>,
    managed_root_override: Option<&Path>,
) -> Result<CopilotModelCache, Box<dyn std::error::Error + Send + Sync>> {
    let root = match managed_root_override {
        Some(path) => path.to_path_buf(),
        None => managed::root().map_err(|error| error.describe("Copilot"))?,
    };
    let binary = managed::resolve_for_turn(&root, args.binary_override)
        .map_err(|error| error.describe("Copilot"))?;
    let auth = load_copilot_auth(pool).await?;
    let acct_key = account_key(&auth);

    let probe_id = Uuid::new_v4();
    let profile = CopilotProfile::prepare(
        &root,
        args.workspace_path,
        args.thread_id,
        Some(probe_id),
        None,
    )?;
    let _guard = ProbeProfileGuard(CopilotProfile {
        profile_dir: profile.profile_dir.clone(),
        state_dir: profile.state_dir.clone(),
    });

    let (mut cmd, secrets) = build_spawn_command(
        &binary.path,
        &profile,
        &args,
        &args.sandbox,
        None,
        auth.enterprise_domain.as_deref(),
        &auth.oauth_token,
    )?;

    let mut child = spawn_below_engine(&mut cmd)?;
    let child_pid = child.id();
    let stdin = child
        .stdin
        .take()
        .ok_or("Failed to capture Copilot stdin for model discovery")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Failed to capture Copilot stdout for model discovery")?;
    let stderr = child.stderr.take().map(|s| StderrTail::spawn(s, secrets));

    let result = async {
        let client = Client::from_streams(
            ClientMode::CodingAgent,
            stdout,
            stdin,
            args.worktree_path.to_path_buf(),
        )
        .map_err(|e| format!("Failed to attach Copilot client for model discovery: {e}"))?;

        tokio::time::timeout(PROBE_TIMEOUT, client.verify_protocol_version())
            .await
            .map_err(|_| "Copilot protocol handshake timed out during model discovery")?
            .map_err(|e| format!("Copilot handshake failed during model discovery: {e}"))?;

        let list = tokio::time::timeout(
            PROBE_TIMEOUT,
            client.rpc().models().list_with_params(ModelsListRequest {
                git_hub_token: Some(auth.oauth_token),
                ..Default::default()
            }),
        )
        .await
        .map_err(|_| "Copilot models.list timed out")?
        .map_err(|e| format!("Copilot models.list failed: {e}"))?;

        parse_model_list(&list, binary.version, Some(acct_key), Utc::now())
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })
    }
    .await;

    if let Some(pid) = child_pid {
        graceful_kill_child_process_group(pid, GROUP_TEARDOWN_GRACE).await;
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    if let Some(stderr) = stderr {
        let tail = stderr.finish().await;
        if result.is_err() && !tail.is_empty() {
            log_legacy!("[CopilotModels] probe stderr: {}", tail);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use copilot_sdk::rpc::{
        AutoTierMetadata, AutoTierStatus, ModelCapabilities, ModelCapabilitiesLimits,
        ModelCapabilitiesSupports, ModelPolicy,
    };

    fn make_tier(
        id: &str,
        fusion_tier: &str,
        enabled: bool,
        picker_visible: Option<bool>,
        reason: Option<&str>,
        message: Option<&str>,
    ) -> AutoTierDescriptor {
        AutoTierDescriptor {
            billing: None,
            description: format!("Tier {fusion_tier}"),
            display_name: fusion_tier.to_string(),
            fusion_tier: Some(fusion_tier.to_string()),
            id: id.to_string(),
            status: AutoTierStatus {
                enabled,
                message: message.map(str::to_string),
                picker_visible,
                reason: reason.map(str::to_string),
            },
            r#type: "fusion".to_string(),
        }
    }

    fn make_model(id: &str, name: &str, disabled: bool, utility: bool) -> Model {
        Model {
            id: id.to_string(),
            name: name.to_string(),
            utility: utility.then_some(true),
            policy: Some(ModelPolicy {
                state: if disabled {
                    ModelPolicyState::Disabled
                } else {
                    ModelPolicyState::Enabled
                },
                terms: None,
            }),
            capabilities: ModelCapabilities {
                limits: Some(ModelCapabilitiesLimits {
                    max_context_window_tokens: Some(200_000),
                    ..Default::default()
                }),
                supports: Some(ModelCapabilitiesSupports {
                    reasoning_effort: Some(true),
                    ..Default::default()
                }),
            },
            supported_reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
            default_reasoning_effort: Some("medium".into()),
            ..Default::default()
        }
    }

    #[test]
    fn parse_model_list_filters_entitled_fusion_tiers_and_servable_models() {
        let list = ModelList {
            auto: Some(AutoTierMetadata {
                default_tier: "standard".into(),
                provider_id: None,
                tiers: vec![
                    make_tier(
                        "hydrafusion-max",
                        "max",
                        false,
                        Some(true),
                        Some("plan_required"),
                        Some("Requires Copilot Max"),
                    ),
                    make_tier("hydrafusion", "high", true, Some(true), None, None),
                    make_tier("standard", "standard", true, None, None, None),
                ],
            }),
            models: vec![
                make_model("auto", "Auto", false, false),
                make_model("fusion", "Fusion", false, false),
                make_model("claude-opus-5-5", "Claude Opus 5.5", false, false),
                make_model("grok-4.6", "Grok 4.6", true, false),
                make_model("gpt-mini-title", "Title Helper", false, true),
            ],
            ..Default::default()
        };

        let cache = parse_model_list(
            &list,
            Some("2.0.10".into()),
            Some("github.com:octocat".into()),
            Utc::now(),
        )
        .unwrap();

        // Entitled tiers are ordered Standard (medium) then High (high); Max is disabled.
        assert_eq!(cache.fusion_tiers, vec!["medium", "high"]);
        assert_eq!(cache.disabled_fusion_tiers.len(), 1);
        assert_eq!(cache.disabled_fusion_tiers[0].effort, "max");
        assert_eq!(
            cache.disabled_fusion_tiers[0].message.as_deref(),
            Some("Requires Copilot Max")
        );

        // Only enabled, non-utility, non-virtual single models appear.
        let model_ids: Vec<&str> = cache.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(model_ids, vec!["claude-opus-5-5"]);

        // Offered list exposes ONLY entitled Fusion tiers and discovered single models.
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let curated = crate::models::copilot_curated_model_options(&registry);
        let offered = offered_list(&cache, &registry, curated);
        let offered_ids: Vec<&str> = offered.iter().map(|m| m.value.as_str()).collect();
        assert_eq!(offered_ids, vec!["fusion", "claude-opus-5-5"]);
        assert_eq!(
            offered[0].reasoning_efforts.as_deref(),
            Some(&["medium".to_string(), "high".to_string()][..])
        );

        // Entitlement error refuses Max loudly with provider message and available tiers.
        assert_eq!(
            fusion_tier_entitlement_error_for_cache(&cache, "medium"),
            None
        );
        assert_eq!(
            fusion_tier_entitlement_error_for_cache(&cache, "high"),
            None
        );
        let err = fusion_tier_entitlement_error_for_cache(&cache, "max")
            .expect("Max must be refused loudly");
        assert!(err.contains("Copilot Fusion Max"), "{err}");
        assert!(err.contains("Requires Copilot Max"), "{err}");
        assert!(err.contains("Standard, High"), "{err}");
    }

    #[test]
    fn omits_fusion_row_when_no_fusion_tiers_are_entitled() {
        let list = ModelList {
            auto: Some(AutoTierMetadata {
                default_tier: "standard".into(),
                provider_id: None,
                tiers: vec![make_tier(
                    "standard",
                    "standard",
                    false,
                    Some(false),
                    Some("org_policy"),
                    None,
                )],
            }),
            models: vec![make_model("claude-sonnet-5.5", "Sonnet 5.5", false, false)],
            ..Default::default()
        };

        let cache = parse_model_list(&list, None, None, Utc::now()).unwrap();
        assert!(cache.fusion_tiers.is_empty());
        let registry = crate::llm::model_registry_db::migrated_test_registry();
        let curated = crate::models::copilot_curated_model_options(&registry);
        let offered = offered_list(&cache, &registry, curated);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].value, "claude-sonnet-5-5");

        let err = fusion_tier_entitlement_error_for_cache(&cache, "medium").unwrap();
        assert!(err.contains("No Copilot Fusion tiers are enabled"), "{err}");
    }

    #[test]
    fn parse_model_list_rejects_empty_response() {
        let empty = ModelList::default();
        let err = parse_model_list(&empty, None, None, Utc::now())
            .expect_err("empty models.list must fail so stale good caches survive");
        assert!(err.contains("no servable models or Fusion tiers"), "{err}");
    }

    #[test]
    fn parse_model_list_keeps_explicit_all_disabled_entitlement_denials() {
        let denied = ModelList {
            auto: Some(AutoTierMetadata {
                default_tier: "standard".into(),
                provider_id: None,
                tiers: vec![make_tier(
                    "standard",
                    "standard",
                    false,
                    Some(true),
                    Some("policy"),
                    Some("Disabled by org"),
                )],
            }),
            models: vec![make_model("claude-sonnet-5.5", "Sonnet 5.5", true, false)],
            ..Default::default()
        };
        let cache = parse_model_list(&denied, None, None, Utc::now())
            .expect("explicit entitlement denials must not be dropped as an empty response");
        assert!(cache.fusion_tiers.is_empty());
        assert!(cache.models.is_empty());
        assert_eq!(cache.disabled_fusion_tiers.len(), 1);
        assert_eq!(cache.disabled_fusion_tiers[0].effort, "medium");
    }

    #[test]
    fn refusals_track_version_account_and_told_state() {
        let mut refusals = CopilotModelRefusals::default();
        assert!(refusals.refuse("gpt-6.2-sol", Some("2.0.10"), None));
        assert!(!refusals.refuse("gpt-6.2-sol", Some("2.0.10"), None));
        assert!(refusals.holds("gpt-6.2-sol"));
        assert!(refusals.untold("gpt-6.2-sol"));
        assert!(refusals.tell("gpt-6.2-sol"));
        assert!(!refusals.untold("gpt-6.2-sol"));

        assert!(refusals.forget("gpt-6.2-sol"));
        assert!(!refusals.holds("gpt-6.2-sol"));

        assert!(refusals.refuse("grok-4.6", Some("2.0.10"), None));
        // Version change clears old refusals.
        assert!(refusals.refuse("claude-opus-5-5", Some("2.0.11"), None));
        assert!(!refusals.holds("grok-4.6"));
        assert!(refusals.holds("claude-opus-5-5"));
    }

    #[test]
    fn needs_refresh_respects_ttl_version_account_and_failure_backoff() {
        let now = Utc::now();
        assert!(needs_refresh(None, None, now, None, None));
        assert!(!needs_refresh(
            None,
            Some(now - chrono::Duration::minutes(10)),
            now,
            None,
            None
        ));

        let cache = CopilotModelCache {
            copilot_version: Some("2.0.10".into()),
            account_key: Some("github.com:octocat".into()),
            discovered_at: now - chrono::Duration::hours(1),
            fusion_tiers: vec!["medium".into()],
            disabled_fusion_tiers: vec![],
            models: vec![],
        };
        assert!(!needs_refresh(
            Some(&cache),
            None,
            now,
            Some("2.0.10"),
            Some("github.com:octocat")
        ));
        assert!(needs_refresh(
            Some(&cache),
            None,
            now,
            Some("2.0.11"),
            Some("github.com:octocat")
        ));
        assert!(needs_refresh(
            Some(&cache),
            None,
            now,
            Some("2.0.10"),
            Some("corp.ghe.com:octocat")
        ));
        assert!(needs_refresh(
            Some(&cache),
            None,
            now + chrono::Duration::hours(25),
            Some("2.0.10"),
            Some("github.com:octocat")
        ));
    }

    #[test]
    fn cache_round_trips_through_workspace_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = CopilotModelCache {
            copilot_version: Some("2.0.10".into()),
            account_key: Some("github.com:octocat".into()),
            discovered_at: Utc::now(),
            fusion_tiers: vec!["medium".into(), "high".into()],
            disabled_fusion_tiers: vec![DisabledFusionTier {
                effort: "max".into(),
                reason: Some("plan".into()),
                message: Some("Requires Max".into()),
            }],
            models: vec![DiscoveredCopilotModel {
                id: "claude-opus-5-5".into(),
                name: "Opus 5.5".into(),
                context_window: Some(200_000),
                supports_reasoning_effort: Some(true),
                supported_reasoning_efforts: Some(vec!["medium".into(), "high".into()]),
                default_reasoning_effort: Some("medium".into()),
            }],
        };
        save_cache(tmp.path(), &cache).unwrap();
        let loaded = load_cache(tmp.path()).unwrap();
        assert_eq!(loaded, cache);
    }
}
