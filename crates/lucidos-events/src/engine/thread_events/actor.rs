use serde::{Deserialize, Serialize};

/// Who semantically drove this request:
/// - `Human`: a person clicked/typed (device, API client, or upstream workspace's human)
/// - `Agent`: an LLM decided (parent thread's agent spawned this, upstream workspace's agent called us)
/// - `Engine`: the runtime/scheduler/recovery decided (no LLM in the loop)
///
/// Orthogonal to `MessageOrigin` (which captures *where* the request entered).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorMode {
    Human,
    Agent,
    Engine,
}

impl ActorMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Engine => "engine",
        }
    }
}

/// Why the engine itself spawned a piece of work without a human or agent prompting it.
/// Surfaced in the route popover so users can see "Engine · auto-resumed after restart".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineReason {
    /// Resume after an interrupted response (chat/CC). Past name was
    /// `session_recovered`, kept as serde alias for old DB rows. Renamed
    /// alongside the `ContinuationStarted` event for the same reasons
    /// (session-vs-thread ambiguity; the new response is a continuation, not a
    /// recovery of the prior one).
    #[serde(alias = "session_recovered")]
    ContinuationStarted,
    /// Generic orphan thread recovery (non-CC).
    OrphanRecovery,
    /// Scheduled trigger fired. `trigger_id` is the trigger's user-facing
    /// `config.id` (a string, typically a v4 UUID) so the route popover can
    /// match it directly against `/api/v1/triggers`.
    Scheduler {
        trigger_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger_name: Option<String>,
        /// The email the trigger's *actor* field resolved to (ADR 0623). The
        /// email, never the operator: a display maps it through the gateway.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_email: Option<String>,
    },
    /// Engine auto-retriggered `/harden` because the marker was stale.
    HardenRetrigger,
    /// Stale Claude Code session detected on startup; changes proposed from its branch.
    StaleSession,
    /// An archived thread's branch held work no change carried, so the
    /// engine set it aside rather than lose it (ADR 0328).
    ArchivedBranchWork,
    /// An integrated sub-thread's parent landed a change that did not carry
    /// the sub-thread's work, so the engine set that work aside (ADR 0465).
    UnmergedIntegratedWork,
    /// A thread kept committing after it handed off to a legacy successor thread.
    /// The successor's change was resolved without that work, so the engine
    /// set it aside.
    SuccessorResidue,
    /// The thread handed off, and the engine sent the handoff's opening to
    /// start its *successor session*.
    SuccessorSession,
    /// Engine opened a merge-conflict resolution: a Tier-2 or Tier-3 merge,
    /// or the lane thread of a lane batch.
    MergeConflict,
    /// A red *main check* opened its *fix thread* (ADR 0464).
    MainCheckRed,
    /// A *main check* that passed with flaky tests opened a *flaky fix thread*.
    MainCheckFlaky,
    /// Engine detected the harden marker is missing: before an apply, or at a
    /// turn end whose proposal it held and told the agent to harden.
    MissingHardening,
    /// Engine held a turn-end proposal because the branch's plan marker does
    /// not satisfy the gate, and told the agent how to set one.
    MissingPlan,
    /// The user approved building the plan, and the turn ended with no source
    /// change, so the engine told the agent to start: the *approved-plan
    /// re-entry*.
    ApprovedPlanUnstarted,
    /// Claude Code swapped the pinned model for another, so after that turn
    /// the engine told the agent to ask the owner what to do: the
    /// *model-swap re-entry*.
    ModelSubstituted,
    /// The session grew past its *context ceiling*, so the engine asked the
    /// agent to hand off: the *ceiling re-entry* (ADR 0629).
    ContextCeiling,
    /// Historical: the engine used to silently apply marketplace plugin updates
    /// in the background and stamped the resulting `PluginInstalled` event with
    /// this reason. That behavior was retired: the engine now checks for
    /// updates and notifies the user, who applies them from the Apps section.
    /// Retained (not constructed by new code) so old `PluginInstalled` events
    /// carrying this actor still deserialize.
    PluginAutoUpdate {
        plugin_id: String,
        marketplace_id: String,
        marketplace_name: String,
    },
    /// The engine seeded a thread to finish a plugin's setup, after the user
    /// confirmed an install or update whose setup instructions were new.
    ///
    /// The engine wrote the seed, so the engine is the origin. The user's
    /// confirm is the authorization, carried as `confirmed_on_device_id`: a
    /// device origin would claim the user typed words they never typed.
    PluginSetup {
        plugin_id: String,
        plugin_name: String,
        /// The version just installed.
        version: String,
        occasion: PluginSetupOccasion,
        /// The device that confirmed, when a device did. The id only; a display
        /// resolves the name, so a rename reaches every event.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmed_on_device_id: Option<String>,
    },
    /// The engine seeded a thread to offer the user's local plugin edits to
    /// the plugin's author, after the user asked for it. Attribution follows
    /// `PluginSetup`.
    PluginUpstreamProposal {
        plugin_id: String,
        plugin_name: String,
        /// The installed version the patch is diffed against.
        version: String,
        /// `data/`-relative path of the patch the thread proposes.
        patch_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmed_on_device_id: Option<String>,
    },
    /// An *event wait* the agent set ended, so the engine re-entered its
    /// thread to say how. `watched` and `wait_reason` copy the `EventWaitStarted`,
    /// which is routinely outside the loaded window by the time this renders.
    EventWait {
        outcome: EventWaitOutcome,
        watched: Vec<String>,
        wait_reason: String,
    },
    /// A *cache keep-alive*: the engine resumed an idle Claude Code session
    /// that waits, so its prompt cache stays warm. The turn leaves no trace.
    CacheKeepAlive,
}

/// The serde `kind` of [`EngineReason::CacheKeepAlive`], for SQL that reads a
/// keep-alive anchor. A test ties it to the tag.
pub const CACHE_KEEP_ALIVE_REASON_KIND: &str = "cache_keep_alive";

/// The serde `kind` of [`EngineReason::EventWait`], for SQL that reads an
/// event-wait re-entry's anchor. A test ties it to the tag.
pub const EVENT_WAIT_REASON_KIND: &str = "event_wait";

/// How an event wait ended, as the re-entry it caused reports it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventWaitOutcome {
    /// A watched event happened.
    Delivered,
    /// The deadline passed first.
    Expired,
}

/// Why a plugin setup thread runs: a first install, or an update that changed
/// the setup instructions or whose author asked to run setup again.
///
/// A separate fact from the version, because a legacy install record can name
/// no version at all. Folding the two would seed such an update as a first
/// install, and the agent would then re-ask everything instead of reusing it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginSetupOccasion {
    FreshInstall,
    /// The plugin was already installed. `from_version` is the version it was
    /// on, when the prior record names one.
    Update {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_version: Option<String>,
        /// Why this update runs setup. A row written before the cause existed
        /// decodes as `InstructionsChanged`, which is what it meant.
        #[serde(default)]
        cause: PluginSetupCause,
    },
}

/// What made a plugin update run setup.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginSetupCause {
    /// The `setup` text differs from the installed version's.
    #[default]
    InstructionsChanged,
    /// The manifest raised its `setup_revision` and the text is the same.
    /// `reason` is the author's `setup_reason`.
    RevisionRaised {
        revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The text differs and the revision rose.
    Both {
        revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Which agent authored a thread event, when a thread carries more than one.
///
/// A thread had exactly one agent until voice put a rented *talker* beside the
/// Lucidos Agent (ADR 0150). So `LucidosAgent` is the `Default`, and a payload
/// naming the origin without naming a participant decodes to it.
///
/// An enum rather than a name string: our own agent is not something a caller
/// could spell two ways, and telling it apart is a `match`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentParticipant {
    /// The workspace's own Lucidos Agent.
    #[default]
    LucidosAgent,
    /// An agent that is not ours, sharing a thread with the Lucidos Agent.
    /// `label` is the speaker name the rendered history prints, so neither
    /// participant reads the other's turn as its own.
    Guest { label: String },
}

impl AgentParticipant {
    /// The name the rendered conversation history calls this participant by.
    ///
    /// Our own agent keeps `Assistant`, unchanged from before a thread could
    /// carry two. Every model reading a transcript already knows that word, and
    /// renaming it would rewrite the history of every existing thread.
    pub fn speaker_label(&self) -> &str {
        match self {
            Self::LucidosAgent => "Assistant",
            Self::Guest { label } => label,
        }
    }
}

/// Direction of a `ThreadLink` origin: which end of the parent⇄child
/// relationship the linked thread sits on relative to the receiving thread.
///
/// - `Parent` — the linked thread *spawned* the receiving thread. Used on
///   the child's first MessageReceived to attribute the spawn.
/// - `Child`  — the linked thread is a *child* of the receiving thread, posting
///   a callback (e.g. `[Child thread completed] ...`) back into the parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadDirection {
    Parent,
    Child,
}

fn default_thread_direction_parent() -> ThreadDirection {
    // Historical DB rows only ever carried the parent direction (the variant
    // used to be named ParentThread). New writes always set it explicitly.
    ThreadDirection::Parent
}

/// Who this thread event is the work of.
///
/// Usually that is where an inbound `MessageReceived` entered, stamped at the
/// HTTP boundary in `api/chat.rs::chat_submit`. `Agent` is the outbound case:
/// an agent in the thread authored the event, and the variant names which one
/// (ADR 0150).
///
/// Optional on the wire so old DB rows deserialize cleanly. The frontend has a
/// `legacyOrigin()` fallback that synthesizes Device / ThreadLink from the
/// legacy `device_id` / `parent_thread_id` fields when origin is missing.
///
/// Invariants enforced at construction in `engine/chat/events.rs`:
/// - `Device { .. }`            ⇒ `mode == ActorMode::Human` (intrinsic)
/// - `Api { mode, .. }`         ⇒ `mode == carried mode` (Human, Agent, or Engine)
/// - `UnattestedCaller { mode, .. }` ⇒ `mode == carried mode`
/// - `Workspace { mode, .. }`   ⇒ `mode == carried mode`
/// - `ThreadLink { mode, .. }`  ⇒ `mode == carried mode`
/// - `Engine { .. }`            ⇒ `mode == ActorMode::Engine` (intrinsic)
///
/// One injection breaks the last line on purpose: an event-wait re-entry
/// (`event_wait::emit_resolution`) pairs an `Engine` origin with
/// `ActorMode::Agent`. Its origin says the engine wrote the words. Its mode
/// says they answer the agent's own subscription, and `held_deliveries` keys
/// on that mode to hold a re-entry behind an open question.
///
/// The caller_* body fields are claims any HTTP client can send. Only a gateway
/// stamp over them builds `Workspace`, and only its verdict is ever read for
/// authorization. Without one they build `UnattestedCaller`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageOrigin {
    /// Owner-authored saved compose content, submitted by an authenticated
    /// agent on owner authority (ADR 0651). This is Human content without a
    /// Device origin: it never opens a fresh owner-authorized turn. The
    /// acceptance event retains the submitter and authority evidence.
    SavedDraft {
        submission_event_id: uuid::Uuid,
        submitted_by_thread_id: uuid::Uuid,
    },
    /// Mode = Human. Human at a known device. `device_id` is the TEXT primary
    /// key from the `devices` table (not necessarily a UUID).
    ///
    /// The id only, never the device's name: a display resolves the name from
    /// the id (`DeviceStore::friendly_name`), so a rename reaches every event.
    /// Older rows carry a `label` key, which deserialization ignores.
    Device { device_id: String },
    /// HTTP request without a `device_id`, and without a `caller_workspace`
    /// body field unless a verified origin token outranks it. Mode is carried explicitly so SDK callers can declare
    /// themselves as agent/engine; defaults to Human for back-compat.
    ///
    /// `source_thread_id` is populated when the request arrived from a
    /// Lucidos-spawned subprocess (CC, `run_bash`, `run_python`, scheduled
    /// script, `lucidos` CLI) — detected via the per-engine-startup token
    /// (`HEADER_AGENT_ORIGIN_TOKEN`). When set, `mode` is `Agent` and the
    /// frontend route popover links back to the spawning thread.
    Api {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_agent: Option<String>,
        /// Defaults to Human because all pre-existing API calls were human-initiated;
        /// agent/engine-initiated API calls must set this explicitly.
        #[serde(default = "default_api_mode")]
        mode: ActorMode,
        /// Spawning thread of the subprocess that issued this request, when
        /// the engine recognised the subprocess origin token. `None` for
        /// external API clients (browsers, real curl, cross-workspace
        /// engines) and for legacy persisted rows that pre-date the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_thread_id: Option<uuid::Uuid>,
        /// The trigger whose fire this subprocess is, read off the same
        /// verified token. A scheduled script has no thread, so the spawn gate
        /// reads its trigger here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emitting_trigger_id: Option<String>,
    },
    /// An API caller the engine cannot tie to a signed identity: it carries
    /// no valid origin token and no gateway stamp. It may read, chat and
    /// write, under this actor and never the owner's.
    ///
    /// What it claimed rides along as a display hint, never as authority.
    UnattestedCaller {
        /// The mode the caller claimed. Defaults to Human, as on `Api`.
        #[serde(default = "default_api_mode")]
        mode: ActorMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_agent: Option<String>,
        /// A device id the request named with no valid stamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_device_id: Option<String>,
        /// The request carried the machine-local token, which proves a process
        /// on this machine and not who runs it (`api::local_auth`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        claimed_local_token: bool,
        /// A `caller_workspace` the request named with no gateway stamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_workspace: Option<String>,
        /// A caller thread named without a gateway stamp. Display only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_thread_id: Option<uuid::Uuid>,
    },
    /// Mode = Human or Agent (carried in `mode`). HTTP request from another
    /// Lucidos workspace, named by the `caller_workspace` body field and
    /// verified by the gateway's stamp over it.
    Workspace {
        workspace: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_gateway: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        routing_gateway: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<uuid::Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_id: Option<uuid::Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_agent: Option<String>,
        /// Upstream intent. Defaults to Human because all pre-existing
        /// cross-workspace calls were human-initiated; agent/engine-initiated
        /// cross-workspace calls must set this explicitly via the body's `mode`
        /// field. Read by `MessageOrigin::mode()` to derive the request's `ActorMode`.
        #[serde(default = "default_workspace_mode")]
        mode: ActorMode,
        /// The calling workspace's spawn-gate verdict on its thread, carried
        /// under a gateway stamp. Every cross-workspace spawn carries one.
        /// `None` is a row written before stamps, which keeps its old reading,
        /// or an actor that never starts a thread (a snapshot restore).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<SpawnVerdict>,
        /// Set when this gateway's remote start setting for the incoming
        /// pairing is Ask: the thread's first turn waits for the owner. Boxed
        /// to keep every `MessageOrigin` small.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_start: Option<Box<RemoteStartAsk>>,
    },
    /// Mode = Agent. An agent thread in the workspace that created this
    /// machine-made workspace, acting here as its owning agent. Only the
    /// gateway's `Act` stamp builds it, after the registry names the caller's
    /// workspace as this workspace's creator.
    OwningAgent {
        workspace_id: String,
        thread_id: uuid::Uuid,
    },
    /// Mode = Human, Agent, or Engine (carried in `mode`). Bidirectional link
    /// to another thread in the same workspace. `direction = Parent` means
    /// the linked thread *spawned* the receiving thread. `direction = Child`
    /// means the linked thread is a child posting a callback back into the
    /// receiving (parent) thread.
    ///
    /// `serde(alias = "parent_thread")` keeps historical DB rows readable —
    /// they all originate from the unidirectional `ParentThread` variant, so
    /// `direction` defaults to `Parent` when missing.
    #[serde(alias = "parent_thread")]
    ThreadLink {
        thread_id: uuid::Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawning_event_id: Option<uuid::Uuid>,
        /// Defaults to Agent because all pre-existing thread links were
        /// LLM-driven; engine-initiated links must set this explicitly.
        /// Read by `MessageOrigin::mode()` to derive the request's `ActorMode`.
        #[serde(default = "default_thread_link_mode")]
        mode: ActorMode,
        #[serde(default = "default_thread_direction_parent")]
        direction: ThreadDirection,
    },
    /// Mode = Agent. An agent participating in this thread authored the event,
    /// and `agent` names which one (ADR 0150). The outbound counterpart of the
    /// variants above, which all name a way IN.
    ///
    /// Not stamped on a user action that merely ends an agent's turn: a
    /// `ResponseCanceled` carries the person who clicked Stop.
    Agent {
        #[serde(default)]
        agent: AgentParticipant,
    },
    /// An inbound webhook fired. `name` is what the user called it, so the
    /// timeline says which hook rather than "API caller".
    ///
    /// Mode is Engine: a webhook is neither a person nor an agent, and Engine
    /// is the existing deterministic, non-human mode. The caller is external
    /// and unauthenticated until the engine verifies it, so nothing here is
    /// ever an authorization input.
    Webhook { webhook_id: String, name: String },
    /// An *event hook* caused this event: one it returned beside the event it
    /// allowed, or one its script emitted (ADR 0746). No hook is asked about
    /// an event a hook caused. Mode is Engine, as for a webhook.
    EventHook { slug: String },
    /// The engine itself initiated this work (recovery, scheduler, retrigger).
    /// Implies `ActorMode::Engine`.
    Engine { reason: EngineReason },
    /// The host system killed the underlying process (engine shutdown, OS signal,
    /// crash, safety net catch). The engine only marks the abort; it didn't
    /// decide to abort. Distinct from `Engine` which represents engine-deliberate
    /// actions (hardening retrigger, merge conflict, scheduler). Renders as
    /// "System" in the UI. Implies `ActorMode::Engine` (deterministic, non-human,
    /// non-agent), but the chip label differentiates from engine-deliberate work.
    System,
}

/// The incoming pairing whose remote start setting is Ask, as the receiving
/// gateway signed it. The start card names it, and Remember sets its setting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteStartAsk {
    pub pairing_id: String,
    pub pairing_label: String,
}

/// What the calling workspace's spawn gate says about the thread that made a
/// cross-workspace call. The receiving workspace honors it and never upgrades
/// it, since only the caller can read the caller's provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpawnVerdict {
    /// The caller's gate would start a coding agent for this thread.
    Allowed,
    /// The caller's gate refuses, for `reason`, in the caller's own words.
    Refused { reason: String },
    /// An unattested caller started the calling thread.
    Unattested,
}

impl SpawnVerdict {
    const ALLOWED: &'static str = "allowed";
    const UNATTESTED: &'static str = "unattested";
    const REFUSED_PREFIX: &'static str = "refused:";

    /// The verdict as a header value. A reason is percent-encoded, since it is
    /// free text and a header value is bytes.
    pub fn to_header(&self) -> String {
        match self {
            Self::Allowed => Self::ALLOWED.to_string(),
            Self::Unattested => Self::UNATTESTED.to_string(),
            Self::Refused { reason } => {
                format!("{}{}", Self::REFUSED_PREFIX, urlencoding::encode(reason))
            }
        }
    }

    /// Read [`Self::to_header`] back. `None` for anything else.
    pub fn from_header(value: &str) -> Option<Self> {
        match value {
            Self::ALLOWED => Some(Self::Allowed),
            Self::UNATTESTED => Some(Self::Unattested),
            _ => {
                let reason = value.strip_prefix(Self::REFUSED_PREFIX)?;
                Some(Self::Refused {
                    reason: urlencoding::decode(reason).ok()?.into_owned(),
                })
            }
        }
    }
}

fn default_workspace_mode() -> ActorMode {
    ActorMode::Human
}

fn default_thread_link_mode() -> ActorMode {
    ActorMode::Agent
}

fn default_api_mode() -> ActorMode {
    ActorMode::Human
}

impl MessageOrigin {
    /// Derive the actor mode from the origin variant. For `Workspace` and
    /// `ThreadLink` this reads the carried field; for the rest the mode is
    /// intrinsic to the variant.
    pub fn mode(&self) -> ActorMode {
        match self {
            Self::Device { .. } | Self::SavedDraft { .. } => ActorMode::Human,
            Self::Api { mode, .. } | Self::UnattestedCaller { mode, .. } => *mode,
            Self::Workspace { mode, .. } | Self::ThreadLink { mode, .. } => *mode,
            Self::Agent { .. } | Self::OwningAgent { .. } => ActorMode::Agent,
            Self::Webhook { .. } | Self::EventHook { .. } | Self::Engine { .. } | Self::System => {
                ActorMode::Engine
            }
        }
    }

    /// The mode an emit site stamps beside `origin`, or `fallback` when there
    /// is none. Deriving it is what keeps the pair from ever mismatching.
    pub fn mode_or(origin: Option<&Self>, fallback: ActorMode) -> ActorMode {
        origin.map_or(fallback, Self::mode)
    }

    /// The local thread whose subprocess made this request, as the origin
    /// token proves. A `Workspace` caller's thread lives in another
    /// workspace, so it never answers here.
    pub fn source_thread_id(&self) -> Option<uuid::Uuid> {
        match self {
            Self::Api {
                source_thread_id, ..
            } => *source_thread_id,
            _ => None,
        }
    }

    /// The agent that authored this event, when an agent did.
    pub fn agent(&self) -> Option<&AgentParticipant> {
        match self {
            Self::Agent { agent } => Some(agent),
            _ => None,
        }
    }

    /// Whether this actor's credentials prove it is the workspace owner: a
    /// stamped device, or a process the machine-local token vouches for.
    pub fn is_proven_owner(&self) -> bool {
        matches!(
            self,
            Self::Device { .. }
                | Self::Api {
                    mode: ActorMode::Engine,
                    source_thread_id: None,
                    emitting_trigger_id: None,
                    ..
                }
        )
    }

    /// Convenience constructor for engine-initiated origins. Tightens emit sites
    /// like `Some(MessageOrigin::engine(EngineReason::ContinuationStarted))`.
    pub fn engine(reason: EngineReason) -> Self {
        Self::Engine { reason }
    }

    /// Convenience constructor for system-killed-process aborts.
    /// Use for `ResponseAborted` paths where the underlying process died
    /// (engine shutdown, safety-net catch, recovery after restart, OS signal).
    /// NOT for engine-deliberate actions like hardening retrigger or scheduler.
    pub fn system() -> Self {
        Self::System
    }

    /// Convenience constructor for child→parent callback origins. The
    /// receiving thread is the parent; `child_thread_id` is the child whose
    /// completion produced the message. Title/spawning_event_id default to
    /// `None` since the parent already has its own thread context.
    pub fn thread_link_child(child_thread_id: uuid::Uuid, mode: ActorMode) -> Self {
        Self::ThreadLink {
            thread_id: child_thread_id,
            title: None,
            spawning_event_id: None,
            mode,
            direction: ThreadDirection::Child,
        }
    }
}

/// The actor every agent archive carries: an agent, and the thread it ran in.
/// The shape an agent subprocess already gets on any route, so the tool and
/// the CLI record the same event.
pub fn agent_thread_actor(caller: uuid::Uuid) -> MessageOrigin {
    MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(caller),
        emitting_trigger_id: None,
    }
}

/// Attribute an in-process tool mutation to the acting agent. The `ThreadLink`
/// opens the acting thread, like the CLI's agent API origin. `Parent` reflects
/// a chat agent acting for work it spawned.
///
/// One definition shared by every agent-tool emit site (repositories, plugins,
/// change apply, Thread Queue policy) so the attribution can't drift per tool.
pub fn agent_tool_actor(thread_id: uuid::Uuid) -> MessageOrigin {
    MessageOrigin::ThreadLink {
        thread_id,
        title: None,
        spawning_event_id: None,
        mode: ActorMode::Agent,
        direction: ThreadDirection::Parent,
    }
}

/// A device as an event actor.
pub fn device_actor(device_id: &str) -> MessageOrigin {
    MessageOrigin::Device {
        device_id: device_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invariant 11 of the unattested-callers plan: an origin stored before
    /// the stamp existed still reads as what it was. The spawn gate cannot
    /// tell a forged past origin from a real one, so nothing reclassifies it.
    #[test]
    fn origins_stored_before_the_stamp_keep_their_kind() {
        let device: MessageOrigin = serde_json::from_value(
            serde_json::json!({ "kind": "device", "device_id": "d1", "label": "Old" }),
        )
        .unwrap();
        assert_eq!(
            device,
            MessageOrigin::Device {
                device_id: "d1".into()
            }
        );
        let workspace: MessageOrigin =
            serde_json::from_value(serde_json::json!({ "kind": "workspace", "workspace": "dev" }))
                .unwrap();
        assert!(matches!(
            workspace,
            MessageOrigin::Workspace {
                mode: ActorMode::Human,
                verdict: None,
                ..
            }
        ));
        let api: MessageOrigin =
            serde_json::from_value(serde_json::json!({ "kind": "api", "mode": "engine" })).unwrap();
        assert!(matches!(
            api,
            MessageOrigin::Api {
                mode: ActorMode::Engine,
                source_thread_id: None,
                ..
            }
        ));
    }

    #[test]
    fn an_unattested_caller_round_trips_and_defaults_to_human() {
        let origin = MessageOrigin::UnattestedCaller {
            mode: ActorMode::Human,
            user_agent: None,
            claimed_device_id: Some("d1".into()),
            claimed_local_token: false,
            claimed_workspace: None,
            claimed_thread_id: None,
        };
        let wire = serde_json::to_value(&origin).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "kind": "unattested_caller", "mode": "human", "claimed_device_id": "d1" })
        );
        assert_eq!(
            serde_json::from_value::<MessageOrigin>(wire).unwrap(),
            origin
        );
        let bare: MessageOrigin =
            serde_json::from_value(serde_json::json!({ "kind": "unattested_caller" })).unwrap();
        assert_eq!(bare.mode(), ActorMode::Human);
        assert!(matches!(
            bare,
            MessageOrigin::UnattestedCaller {
                claimed_local_token: false,
                claimed_thread_id: None,
                ..
            }
        ));
    }

    #[test]
    fn a_claimed_local_token_rides_the_wire_only_when_set() {
        let origin = MessageOrigin::UnattestedCaller {
            mode: ActorMode::Engine,
            user_agent: None,
            claimed_device_id: None,
            claimed_local_token: true,
            claimed_workspace: None,
            claimed_thread_id: None,
        };
        let wire = serde_json::to_value(&origin).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "kind": "unattested_caller", "mode": "engine", "claimed_local_token": true })
        );
        assert_eq!(
            serde_json::from_value::<MessageOrigin>(wire).unwrap(),
            origin
        );
    }

    #[test]
    fn a_stamped_workspace_origin_round_trips_its_verdict() {
        let origin = MessageOrigin::Workspace {
            workspace: "dev".into(),
            caller_gateway: None,
            routing_gateway: None,
            thread_id: None,
            event_id: None,
            user_agent: None,
            mode: ActorMode::Agent,
            remote_start: None,
            verdict: Some(SpawnVerdict::Refused {
                reason: "no grant".into(),
            }),
        };
        let wire = serde_json::to_value(&origin).unwrap();
        assert_eq!(
            wire["verdict"],
            serde_json::json!({ "kind": "refused", "reason": "no grant" })
        );
        assert_eq!(
            serde_json::from_value::<MessageOrigin>(wire).unwrap(),
            origin
        );
    }

    #[test]
    fn a_verdict_round_trips_through_its_header_form() {
        for verdict in [
            SpawnVerdict::Allowed,
            SpawnVerdict::Unattested,
            SpawnVerdict::Refused {
                reason: "The trigger \u{201c}N\u{e5}r\u{201d} has no grant.\nTick it.".into(),
            },
            SpawnVerdict::Refused {
                reason: String::new(),
            },
        ] {
            let header = verdict.to_header();
            assert!(
                header
                    .bytes()
                    .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b)),
                "{header:?} must be a valid header value"
            );
            assert_eq!(SpawnVerdict::from_header(&header), Some(verdict));
        }
    }

    #[test]
    fn a_malformed_verdict_header_reads_as_none() {
        for bad in [
            "",
            "Allowed",
            "refused",
            "refused%3a",
            "owner",
            "refused:%ff",
        ] {
            assert_eq!(SpawnVerdict::from_header(bad), None, "{bad:?}");
        }
    }
}
