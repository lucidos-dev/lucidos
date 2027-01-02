use std::ffi::OsStr;
use std::future::Future;
use std::path::Path;

use lucidos_home::source_builds::{store_holding, BUILD_TREE_DIR, LAUNCH_DIR};
use lucidos_installs::records::{headless_prefix, runtime_dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{BoxError, EventEmitter, MountNamespaceCause, PgPool, SandboxStatus, SystemEvent};
use crate::paths;
use crate::paths::ENGINE_EXE_NAME;

pub(super) const SETTINGS_PAGE: &str = "Settings → Permissions → Agent sandbox";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppArmorAdvice {
    executable: Option<String>,
    #[serde(flatten)]
    block: AppArmorBlock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum AppArmorBlock {
    MissingProfile {
        profile: Option<AppArmorProfile>,
    },
    ProfileDenied {
        profile: String,
        step: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        starting_profile: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AppArmorProfile {
    pub(super) filename: String,
    pub(super) text: String,
}

impl AppArmorAdvice {
    pub(super) fn for_executable(cause: MountNamespaceCause, exe: Option<&Path>) -> Option<Self> {
        let block = match cause {
            MountNamespaceCause::AppArmorMissingProfile => AppArmorBlock::MissingProfile {
                profile: exe.and_then(|exe| {
                    profile_for(exe, store_holding(exe).as_deref(), paths::can_guard)
                }),
            },
            MountNamespaceCause::AppArmorProfile {
                profile,
                step,
                starting_profile,
            } => AppArmorBlock::ProfileDenied {
                profile,
                step: step.to_string(),
                starting_profile,
            },
            MountNamespaceCause::ProbeIncomplete | MountNamespaceCause::Other => return None,
        };
        Some(Self {
            executable: exe.map(display_executable),
            block,
        })
    }

    fn notice_id(&self) -> Uuid {
        const NAMESPACE: Uuid = uuid::uuid!("8d569ec0-173d-43e3-bf31-05f70fe9b14b");
        let identity = match &self.block {
            AppArmorBlock::MissingProfile {
                profile: Some(profile),
            } => format!("new:{}", profile.filename),
            AppArmorBlock::MissingProfile { profile: None } => {
                format!("no-pattern:{:?}", self.executable)
            }
            AppArmorBlock::ProfileDenied {
                profile,
                starting_profile,
                ..
            } => {
                let profile = starting_profile.as_ref().unwrap_or(profile);
                format!("named:{profile}")
            }
        };
        Uuid::new_v5(&NAMESPACE, identity.as_bytes())
    }
}

pub(super) fn display_executable(exe: &Path) -> String {
    let mut display = String::new();
    for ch in exe.to_string_lossy().chars() {
        if ch.is_control() {
            display.extend(ch.escape_default());
        } else {
            display.push(ch);
        }
    }
    display
}

pub(super) fn profile_for(
    exe: &Path,
    store: Option<&Path>,
    guarded: impl Fn(&Path) -> bool,
) -> Option<AppArmorProfile> {
    let literal_exe = literal_path(exe)?;
    let pattern = if exe.file_name() == Some(OsStr::new(ENGINE_EXE_NAME))
        && !paths::path_is_in_cc_worktree(exe)
    {
        update_stable_pattern(exe, store, guarded).unwrap_or(literal_exe)
    } else {
        literal_exe
    };
    let digest = Sha256::digest(pattern.as_bytes());
    let suffix: String = format!("{digest:x}").chars().take(16).collect();
    let filename = format!("lucidos-engine-source-{suffix}");
    let text = format!(
        "abi <abi/4.0>,\ninclude <tunables/global>\n\
         profile {filename} \"{pattern}\" flags=(unconfined) {{\n  userns,\n}}\n"
    );
    Some(AppArmorProfile { filename, text })
}

fn update_stable_pattern(
    exe: &Path,
    store: Option<&Path>,
    guarded: impl Fn(&Path) -> bool,
) -> Option<String> {
    // INVARIANT: Wildcards start below a protected root and never cross a slash.
    if let Some(store) = store {
        let stores = store.parent()?;
        let launch = paths::published_launch_dir(exe)?;
        let tree = launch.parent()?.parent()?.parent()?;
        if tree != store.join(BUILD_TREE_DIR) || !guarded(stores) {
            return None;
        }
        return Some(format!(
            "{}/*/{BUILD_TREE_DIR}/{LAUNCH_DIR}/*/*/{ENGINE_EXE_NAME}",
            literal_path(stores)?
        ));
    }
    let runtime = runtime_dir(&headless_prefix(exe)?);
    if !guarded(&runtime) {
        return None;
    }
    let release_prefix = lucidos_installs::RUNTIME_RELEASE_PREFIX;
    Some(format!(
        "{}/{release_prefix}*/{ENGINE_EXE_NAME}",
        literal_path(&runtime)?
    ))
}

fn literal_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if !path.is_absolute() || text.chars().any(char::is_control) {
        return None;
    }
    let mut pattern = String::new();
    for ch in text.chars() {
        match ch {
            // AppArmor's quoted token and its glob parser both interpret escapes.
            '\\' => pattern.push_str(r"\\\\"),
            // Break the variable opener `@{` before AppArmor expands variables.
            '@' => pattern.push_str("[@]"),
            '"' | '*' | '?' | '[' | ']' | '{' | '}' => {
                pattern.push('\\');
                pattern.push(ch);
            }
            _ => pattern.push(ch),
        }
    }
    Some(pattern)
}

pub(super) async fn notify<F: Future<Output = Result<Option<AppArmorAdvice>, BoxError>>>(
    checked: &tokio::sync::OnceCell<()>,
    pool: &PgPool,
    bus: &dyn EventEmitter,
    status: &SandboxStatus,
    inside_sandbox: bool,
    load_advice: impl FnOnce() -> F,
) -> Result<(), BoxError> {
    if !matches!(status, SandboxStatus::Enforced) || inside_sandbox {
        return Ok(());
    }
    checked
        .get_or_try_init(|| async {
            if let Some(advice) = load_advice().await? {
                publish_notice(pool, bus, advice.notice_id()).await?;
            }
            Ok(())
        })
        .await
        .copied()
}

async fn publish_notice(pool: &PgPool, bus: &dyn EventEmitter, id: Uuid) -> Result<(), BoxError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await?;
    if !exists {
        bus.emit_system_once(id, SystemEvent::NotificationCreated {
            id: id.to_string(),
            title: "AppArmor blocks part of the agent sandbox".into(),
            message: format!("Reviews cannot start, and folder-scoped triggers lose metadata protection outside their write scope. See {SETTINGS_PAGE}."),
            task_id: None,
            app_id: None,
            thread_id: None,
            event_id: None,
            tap: crate::engine::thread_events::notification::SettingsPage::PERMISSIONS.tap(),
            actor: None,
            audience: None,
            push_group: None,
        }).await?;
    }
    Ok(())
}
