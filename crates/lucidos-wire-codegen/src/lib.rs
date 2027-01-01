//! Generates the frontend's wire types from the Rust event source.
//!
//! Rust is the source of truth for event types. Only event NAMES used to reach
//! TypeScript by generation, so a new Rust variant was loud and a new Rust
//! FIELD was silent.
//!
//! **The wire shape is not the enum alone.** It is:
//!
//! ```text
//! ThreadEvent variant  +  EventMeta fields  +  API stamps  -  API strips
//! ```
//!
//! `EventMeta::apply` merges `request_event_id`, `channel` and `actor` into
//! every payload. The snapshot endpoint (`api/threads/events_snapshot.rs`) then
//! drops two big fields and stamps two markers. Both halves are declared below,
//! beside the retired variants old DB rows still carry.
//!
//! View models are NOT generated. `store/types.ts` types such as
//! `ContextCapture` add frontend-only fields on purpose, and they consume these
//! generated types rather than re-spelling them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// Every named type a wire payload can reach, and the file that declares it.
///
/// This is the forcing function. [`ts_type`] refuses a type that is not here.
/// A payload field naming a new supporting type therefore fails the generator,
/// with that type's name in the message.
const TYPE_SOURCES: &[(&str, &str)] = &[
    ("ChangeContent", "engine/thread_events/plan.rs"),
    ("PlanScope", "engine/thread_events/plan.rs"),
    ("PlanKind", "engine/thread_events/plan.rs"),
    ("PlanApprovalKind", "engine/thread_events/plan.rs"),
    (
        "BillingAttribution",
        "engine/thread_events/billing_provider.rs",
    ),
    ("BillingProvider", "llm/billing_provider.rs"),
    ("BillingMode", "engine/thread_events/billing_provider.rs"),
    (
        "RecordedProvider",
        "engine/thread_events/billing_provider.rs",
    ),
    (
        "UnknownRecordedProvider",
        "engine/thread_events/billing_provider.rs",
    ),
    (
        "BillingEvidenceSource",
        "engine/thread_events/billing_provider.rs",
    ),
    (
        "UnresolvedBillingReason",
        "engine/thread_events/billing_provider.rs",
    ),
    ("ComposeReport", "core/store/mod.rs"),
    ("ComposeRestoration", "core/store/mod.rs"),
    ("SpendCapNotice", "llm/spend_cap.rs"),
    ("SpendCapSource", "llm/spend_cap.rs"),
    ("SpendCapFallback", "llm/spend_cap.rs"),
    ("ProviderKind", "../../lucidos-capabilities/src/provider.rs"),
    ("ReactionSide", "engine/thread_events/reaction.rs"),
    ("ReactionTarget", "engine/thread_events/reaction.rs"),
    ("Reactor", "engine/thread_events/reaction.rs"),
    ("ToolResultOutcome", "engine/thread_events/event.rs"),
    ("ToolFailureKind", "engine/thread_events/event.rs"),
    ("RecoveredCompose", "engine/thread_events/event.rs"),
    ("AgentDraft", "engine/thread_events/event.rs"),
    ("AgentSignInTarget", "engine/thread_events/event.rs"),
    ("TerminalExitCause", "engine/thread_events/event.rs"),
    (
        "CodingAgentMcpServerStatus",
        "engine/thread_events/event.rs",
    ),
    ("BackgroundWaitTiming", "engine/thread_events/event.rs"),
    ("ActorMode", "engine/thread_events/actor.rs"),
    ("AgentParticipant", "engine/thread_events/actor.rs"),
    ("CodingAgentExit", "engine/thread_events/agent_exit.rs"),
    ("CodingAgentExitStage", "engine/thread_events/agent_exit.rs"),
    ("ProviderError", "engine/thread_events/provider_error.rs"),
    ("TurnEndFacts", "engine/thread_events/turn_end_facts.rs"),
    ("TurnEndStatus", "engine/thread_events/turn_end_facts.rs"),
    ("EngineReason", "engine/thread_events/actor.rs"),
    ("MessageOrigin", "engine/thread_events/actor.rs"),
    ("SpawnVerdict", "engine/thread_events/actor.rs"),
    ("RemoteStartAsk", "engine/thread_events/actor.rs"),
    ("PluginSetupOccasion", "engine/thread_events/actor.rs"),
    ("PluginSetupCause", "engine/thread_events/actor.rs"),
    ("EventWaitOutcome", "engine/thread_events/actor.rs"),
    ("HandoffRequest", "engine/thread_events/handoff_request.rs"),
    (
        "CacheKeepAliveStatus",
        "engine/thread_events/keep_alive_status.rs",
    ),
    (
        "CacheKeepAliveNotKeptReason",
        "engine/thread_events/keep_alive_status.rs",
    ),
    ("CapOdds", "engine/thread_events/keep_alive_status.rs"),
    ("CapSource", "engine/thread_events/keep_alive_status.rs"),
    ("PlannedWake", "engine/thread_events/expected_wake.rs"),
    ("WakeBucket", "engine/thread_events/expected_wake.rs"),
    ("WakeSource", "engine/thread_events/expected_wake.rs"),
    ("ThreadDirection", "engine/thread_events/actor.rs"),
    ("CaptureFormat", "engine/thread_events/capture.rs"),
    ("AbortCause", "engine/thread_events/cause.rs"),
    ("AgentPauseCause", "engine/thread_events/cause.rs"),
    ("CancelCause", "engine/thread_events/cause.rs"),
    ("EventWaitCancelCause", "engine/thread_events/cause.rs"),
    ("AutomationUnpauseCause", "engine/thread_events/cause.rs"),
    ("HoldLiftCause", "engine/thread_events/cause.rs"),
    ("UnproposedReason", "engine/thread_events/cause.rs"),
    ("UnqueueReason", "engine/thread_events/cause.rs"),
    ("FormRequestOutcome", "engine/thread_events/form_request.rs"),
    ("ApplyAnswerStatus", "engine/thread_events/apply.rs"),
    ("ApplyNowOutcome", "engine/thread_events/apply_now.rs"),
    ("McpEnablementSource", "engine/thread_events/mcp.rs"),
    ("Dashboard", "engine/thread_events/dashboard.rs"),
    ("LegacyArrangedTile", "engine/thread_events/dashboard.rs"),
    ("WidgetSize", "core/apps.rs"),
    ("TileSize", "core/apps.rs"),
    ("EventChannel", "engine/thread_events/channel.rs"),
    ("TriggerInvocation", "engine/thread_events/channel.rs"),
    ("FireRetry", "engine/thread_events/channel.rs"),
    ("RetryOf", "engine/thread_events/channel.rs"),
    ("RetrySkipReason", "engine/thread_events/channel.rs"),
    (
        "ScriptTriggerRetryOutcome",
        "engine/thread_events/channel.rs",
    ),
    ("AnswerKind", "engine/thread_events/question.rs"),
    ("HookChoice", "core/event_hooks.rs"),
    ("HookInputCard", "core/event_hooks.rs"),
    ("HookAction", "core/event_hooks.rs"),
    ("ProposalHookRefusal", "core/event_hooks.rs"),
    ("QuestionBatch", "engine/thread_events/question.rs"),
    ("QuestionOption", "engine/thread_events/question.rs"),
    ("OptionDomainEvent", "engine/thread_events/question.rs"),
    ("WidgetEmbed", "engine/thread_events/question.rs"),
    ("OwnerApproval", "engine/thread_events/question.rs"),
    ("Action", "engine/thread_events/permission/action.rs"),
    ("Lifetime", "engine/thread_events/permission/mod.rs"),
    ("Holder", "engine/thread_events/permission/mod.rs"),
    ("PermissionChoice", "engine/thread_events/permission/mod.rs"),
    ("GrantBreadth", "engine/thread_events/permission/mod.rs"),
    ("PreparedCard", "engine/thread_events/permission/mod.rs"),
    ("PreparedOption", "engine/thread_events/permission/mod.rs"),
    (
        "PermissionRequest",
        "engine/thread_events/permission/mod.rs",
    ),
    ("JudgeFailureInfo", "engine/thread_events/permission/mod.rs"),
    ("JudgeSuggestion", "engine/thread_events/permission/mod.rs"),
    ("JudgedCommand", "engine/thread_events/permission/mod.rs"),
    ("RecheckOutcome", "engine/thread_events/permission/mod.rs"),
    ("GrantLines", "engine/thread_events/permission/mod.rs"),
    ("GrantFile", "core/grants.rs"),
    ("PickedBy", "engine/thread_events/permission/mod.rs"),
    ("Batch", "engine/thread_events/permission/batch.rs"),
    ("BatchItem", "engine/thread_events/permission/batch.rs"),
    (
        "TriggerModelPick",
        "engine/thread_events/permission/batch.rs",
    ),
    (
        "BatchItemOutcome",
        "engine/thread_events/permission/batch.rs",
    ),
    (
        "ClassifiedOrigin",
        "engine/thread_events/permission/batch.rs",
    ),
    ("LegacyLane", "engine/thread_events/permission/legacy.rs"),
    ("LegacyPick", "engine/thread_events/permission/legacy.rs"),
    ("PlanBinding", "engine/thread_events/permission/batch.rs"),
    (
        "SideEffectCategory",
        "engine/thread_events/permission/side_effect.rs",
    ),
    ("TodoItem", "engine/thread_events/todo.rs"),
    ("TodoStatus", "engine/thread_events/todo.rs"),
    ("TriageProposalEntry", "engine/thread_events/triage.rs"),
    ("RecalledMemory", "engine/thread_events/memory.rs"),
    ("MemorySource", "engine/thread_events/memory.rs"),
    ("ChildCompletionStatus", "engine/thread_events/session.rs"),
    ("HandoffConsent", "engine/thread_events/session.rs"),
    ("SubThreadPendingChange", "engine/thread_events/session.rs"),
    ("IntegratedBranch", "engine/thread_events/session.rs"),
    ("SessionEndReason", "engine/thread_events/session.rs"),
    ("SessionContinuity", "engine/thread_events/session.rs"),
    ("FreshSessionReason", "engine/thread_events/session.rs"),
    ("HandoffOpening", "engine/thread_events/session.rs"),
    ("HandoffCause", "engine/thread_events/session.rs"),
    ("SessionStart", "engine/thread_events/session.rs"),
    ("VoiceSessionEndReason", "engine/thread_events/session.rs"),
    ("WakeMode", "engine/thread_events/session.rs"),
    ("ReviewRange", "engine/thread_events/session.rs"),
    ("CeilingSource", "engine/thread_events/context_ceiling.rs"),
    ("CeilingCrossing", "engine/thread_events/context_ceiling.rs"),
    ("AutoCompactArm", "engine/thread_events/auto_compact.rs"),
    ("SandboxMode", "engine/thread_events/session.rs"),
    ("CheckpointProgress", "engine/thread_events/checkpoint.rs"),
    ("IntelligenceRung", "llm/intelligence_rungs.rs"),
    ("ApiUsage", "llm/api_usage.rs"),
    ("CacheLifetime", "llm/cache_lifetime.rs"),
    ("ContextProducer", "engine/thread_events/context_capture.rs"),
    ("ContextPurpose", "engine/thread_events/context_capture.rs"),
    ("ContextRole", "engine/thread_events/context_capture.rs"),
    ("ContextSection", "engine/thread_events/context_capture.rs"),
    ("ModalityUsage", "llm/api_usage.rs"),
    ("ServiceTier", "llm/provider.rs"),
    ("CallFailure", "llm/call_trace.rs"),
    (
        "CodingAgentKind",
        "engine/thread_events/coding_agent_kind.rs",
    ),
    ("AllowScope", "engine/thread_events/tool_grant.rs"),
    ("CoveringGrant", "engine/thread_events/tool_grant.rs"),
    ("GrantOffer", "engine/thread_events/tool_grant.rs"),
    ("OfferWithheld", "engine/thread_events/tool_grant.rs"),
    ("EventSubscription", "core/event_subscription/mod.rs"),
    ("CodingAgent", "core/coding_agent.rs"),
];

/// Types the generated file IMPORTS instead of declaring.
///
/// `thread-lifecycle.ts` already emits these two from the same Rust enums, and
/// two declarations of one type is the drift this file exists to end.
const IMPORTED_TYPES: &[(&str, &str)] = &[
    ("EventChannel", "./thread-lifecycle"),
    ("SessionEndReason", "./thread-lifecycle"),
];

/// The file `render` fills, relative to the repo root.
pub const WIRE_FILE: &str = "crates/lucidos-app/src/generated/thread-event-wire.ts";
/// Where the reader searches for the source it parses, under the repo root.
/// `lucidos-events` holds the wire types and `ThreadEvent`; `lucidos-core`
/// holds `core/codegen.rs` (`REGENERATE`).
const SOURCE_ROOTS: &[&str] = &["crates/lucidos-events/src", "crates/lucidos-core/src"];
const REGENERATE_SOURCE: &str = "core/codegen.rs";
const EVENT_SOURCE: &str = "engine/thread_events/event.rs";
const EVENT_IMPL_SOURCE: &str = "engine/thread_events/event_impl.rs";

// ---------------------------------------------------------------------------
// Declared divergences between the Rust type and the wire
// ---------------------------------------------------------------------------

/// Cross-cutting fields `EventMeta::apply` merges into every payload.
///
/// Inlined per member rather than intersected onto the union, so narrowing on
/// `type` keeps working. A variant that declares one of these itself keeps its
/// own (the four change events predate the `EventMeta` path).
const META_FIELDS: &[(&str, &str, &str)] = &[
    (
        "request_event_id",
        "string",
        "Links this event back to the request that opened the turn.",
    ),
    (
        "channel",
        "EventChannel",
        "Source channel. Always set on an origin event.",
    ),
    (
        "actor",
        "MessageOrigin",
        "Who initiated. Absent when an internal state machine acted.",
    ),
];

/// Fields the snapshot endpoint DROPS before the client sees them.
///
/// The wire type has to call them optional even though Rust requires them. See
/// `strip_context_capture_sections`, `strip_tool_result_content` and
/// `strip_tool_call_args` in `api/threads/events_snapshot.rs`. The live stream
/// strips both tool calls' `args` and `CodingAgentToolResult.result` too
/// (`EmittedEvent::to_sse_json`). A lazy fetch covers every one.
///
/// The coding-agent rows are the heaviest a workspace holds, and for months
/// the strips knew only the chat channel's names. `CodingAgentToolCalled.args`
/// alone was 606 kB of one reported thread's 1835 kB.
const STRIPPED_FIELDS: &[(&str, &str)] = &[
    ("ContextCaptured", "sections"),
    ("ContextCaptured", "tools"),
    ("ToolResult", "result"),
    ("CodingAgentToolResult", "result"),
    ("CodingAgentToolCalled", "args"),
    ("ToolCalled", "args"),
];

/// Markers the snapshot endpoint STAMPS on, which no Rust variant declares.
const STAMPED_FIELDS: &[(&str, &str, &str)] = &[
    (
        "ContextCaptured",
        "sections_stripped",
        "Server dropped `sections` and `tools` here. The modal lazy-fetches them.",
    ),
    (
        "ToolResult",
        "result_stripped",
        "Server dropped `result` here. The step detail lazy-fetches it.",
    ),
    (
        "CodingAgentToolResult",
        "result_stripped",
        "Server dropped `result` here. The step detail lazy-fetches it.",
    ),
    (
        "CodingAgentToolCalled",
        "args_stripped",
        "Server dropped `args` here. The step detail lazy-fetches them. \
         `description` is filled from `describe_cc_tool` first, so the inline \
         step label never waits on that fetch.",
    ),
    (
        "ToolCalled",
        "args_stripped",
        "Server dropped `args` here. The step detail lazy-fetches them. \
         `description` is filled from `describe_tool` first. A `generate_image` \
         call keeps its args, since its image is described by the prompt.",
    ),
];

/// Fields only OLD rows carry. Rust dropped them and the projection still reads
/// them, so they can be neither generated nor deleted.
const LEGACY_FIELDS: &[(&str, &str, &str, &str)] = &[
    (
        "ThoughtStreamed",
        "context_tokens",
        "number",
        "Legacy row only. Superseded by `ContextCaptured`.",
    ),
    (
        "ThoughtStreamed",
        "context_messages",
        "number",
        "Legacy row only. Superseded by `ContextCaptured`.",
    ),
    (
        "ThoughtStreamed",
        "trimmed",
        "boolean",
        "Legacy row only. Superseded by `ContextCaptured`.",
    ),
];

/// Arms the Rust enum no longer has, which old DB rows still carry.
///
/// A serde alias reads an old NAME into the current arm. But the snapshot
/// endpoint serves the raw JSONB column, so the alias never runs and the old
/// spelling reaches the frontend as written. Containment is asserted one way
/// only for that reason (see `thread-event-union.test.ts`).
const LEGACY_VARIANTS: &[LegacyVariant] = &[
    LegacyVariant {
        owner: "EngineReason",
        name: "session_recovered",
        doc: "The pre-rename name for `continuation_started`, carried by rows written before the rename.",
        fields: &[],
    },
    LegacyVariant {
        owner: "ThreadEvent",
        name: "ContextTokensMeasured",
        doc: "Retired. The pre-`ContextCaptured` token measurement.",
        fields: &[("input_tokens", "number")],
    },
    LegacyVariant {
        owner: "ThreadEvent",
        name: "ContextAssembled",
        doc: "Retired. The pre-`ContextCaptured` context snapshot.",
        fields: &[
            ("sections", "ContextSection[]"),
            ("tools", "string[]"),
            ("model", "string"),
            ("total_chars", "number"),
        ],
    },
    LegacyVariant {
        owner: "ThreadEvent",
        name: "MemorySearched",
        doc: "The pre-rename name for `MemoryRecalled`. The snapshot endpoint serves the raw `event_type` column, so the Rust serde alias never reaches us.",
        fields: &[("results?", "number"), ("queries?", "string[]")],
    },
    LegacyVariant {
        owner: "ThreadEvent",
        name: "WidgetRestored",
        doc: "The pre-rename name for `WidgetPinned`. The snapshot endpoint serves the raw `event_type` column, so the Rust serde alias never reaches us.",
        fields: &[("app_id", "string")],
    },
    LegacyVariant {
        owner: "ThreadEvent",
        name: "WidgetHidden",
        doc: "The pre-rename name for `WidgetUnpinned`. The snapshot endpoint serves the raw `event_type` column, so the Rust serde alias never reaches us.",
        fields: &[("app_id", "string")],
    },
];

/// One union member the Rust enum no longer has, spelled out for the emitter.
struct LegacyVariant {
    /// The type that carries it: `ThreadEvent`, or a supporting tagged enum.
    owner: &'static str,
    name: &'static str,
    doc: &'static str,
    /// Field name and TypeScript type. A trailing `?` marks it optional.
    fields: &'static [(&'static str, &'static str)],
}

/// Fields whose wire type is narrower than the Rust type.
///
/// `condition::validate` refuses anything but an object at the write surface
/// and `evaluate` answers false for one, so `Option<Value>` is an object in
/// practice. The trigger form and the SDK both say so too.
const FIELD_TYPE_OVERRIDES: &[(&str, &str, &str)] = &[
    ("EventSubscription", "condition", "Record<string, unknown>"),
    // The coding agent's tool arguments are always a JSON object.
    (
        "CodingAgentPermissionRequest",
        "input",
        "Record<string, unknown>",
    ),
    // Widened because the snapshot serves the raw column: a row written
    // before the Phase 4 reasons still carries a retired string, which no
    // serde alias rewrites on the way out.
    ("SessionEnded", "reason", "SessionEndReason | string"),
    // An unknown reset is serialized as null, rather than omitted.
    ("SpendCapNotice", "resets_at", "string | null"),
];

/// Longest doc paragraph carried into the generated file.
///
/// `scripts/lib/prose_scan.sh` caps a comment block at 20 lines, delimiters
/// included, and the generated file is scanned like any other source. Only the
/// first paragraph is carried; the rest stays in the Rust source.
const MAX_DOC_LINES: usize = 18;

const DOC_TRUNCATED_NOTE: &str = "Full reasoning is on the Rust variant.";

// ---------------------------------------------------------------------------
// Intermediate representation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
struct Doc(Vec<String>);

impl Doc {
    /// The first paragraph, capped. The bool says whether anything was cut.
    fn first_paragraph(&self) -> (Vec<String>, bool) {
        let para: Vec<String> = self
            .0
            .iter()
            .take_while(|l| !l.is_empty())
            .cloned()
            .collect();
        let cut = para.len() < self.0.len() || para.len() > MAX_DOC_LINES;
        (para.into_iter().take(MAX_DOC_LINES).collect(), cut)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Field {
    name: String,
    ts_type: String,
    optional: bool,
    doc: Doc,
}

#[derive(Debug, Clone, PartialEq)]
struct Variant {
    name: String,
    fields: Vec<Field>,
    doc: Doc,
}

#[derive(Debug, Clone, PartialEq)]
enum TypeDef {
    /// A serde unit enum. Becomes a union of string literals.
    StringUnion { values: Vec<String>, doc: Doc },
    /// An internally tagged enum. Becomes a discriminated union.
    TaggedUnion {
        tag: String,
        variants: Vec<Variant>,
        doc: Doc,
    },
    /// An externally tagged enum: unit strings or objects keyed by variant.
    ExternalUnion {
        variants: Vec<(Variant, bool)>,
        doc: Doc,
    },
    /// A struct. Becomes an interface.
    Interface { fields: Vec<Field>, doc: Doc },
    /// A transparent or custom-serde type alias (for example `string`).
    Alias { ts_type: String, doc: Doc },
}

/// Everything parsed out of the Rust source, ready to emit.
struct Ir {
    /// Supporting types, keyed by Rust name.
    types: BTreeMap<String, TypeDef>,
    /// `ThreadEvent` variants, in declaration order.
    variants: Vec<Variant>,
    /// Names `is_persisted` reports as transient.
    transient: BTreeSet<String>,
    /// The command the header names, read from `REGENERATE_SOURCE`.
    regenerate: String,
}

// ---------------------------------------------------------------------------
// Serde attribute reading
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SerdeAttrs {
    rename: Option<String>,
    rename_all: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    transparent: bool,
    has_default: bool,
    skip_serializing_if: bool,
    skip: bool,
    flatten: bool,
    with_attr: bool,
}

fn serde_attrs(attrs: &[syn::Attribute]) -> SerdeAttrs {
    let mut out = SerdeAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        // A parse error here can only mean an attribute shape this reader does
        // not model. It cannot silently change the wire, and the emitted file
        // is diffed against the checked-in one, so a surprise still shows up.
        let _ = attr.parse_nested_meta(|meta| {
            let key = meta
                .path
                .get_ident()
                .map(|i| i.to_string())
                .unwrap_or_default();
            let value = || {
                meta.value()
                    .ok()
                    .and_then(|v| v.parse::<syn::LitStr>().ok())
                    .map(|s| s.value())
            };
            match key.as_str() {
                "rename" => out.rename = value(),
                "rename_all" => out.rename_all = value(),
                "tag" => out.tag = value(),
                "content" => out.content = value(),
                "untagged" => out.untagged = true,
                "transparent" => out.transparent = true,
                "default" => {
                    out.has_default = true;
                    value();
                }
                "skip_serializing_if" => {
                    out.skip_serializing_if = true;
                    value();
                }
                "skip" => out.skip = true,
                "flatten" => out.flatten = true,
                "with" | "serialize_with" | "deserialize_with" => {
                    out.with_attr = true;
                    value();
                }
                _ => {
                    value();
                }
            }
            Ok(())
        });
    }
    out
}

fn doc_of(attrs: &[syn::Attribute]) -> Doc {
    let mut lines = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            continue;
        }
        if let syn::Meta::NameValue(nv) = &attr.meta {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = &nv.value
            {
                lines.push(s.value().trim().to_string());
            }
        }
    }
    Doc(lines)
}

fn to_snake(name: &str) -> String {
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

fn to_camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper_next = false;
    for ch in name.chars() {
        if ch == '_' {
            upper_next = true;
            continue;
        }
        if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn apply_rename_all(name: &str, rule: Option<&str>) -> Result<String, String> {
    let Some(rule) = rule else {
        return Ok(name.to_string());
    };
    match rule {
        "PascalCase" => Ok(name.to_string()),
        "camelCase" => Ok(to_camel(name)),
        "lowercase" => Ok(name.to_lowercase()),
        "UPPERCASE" => Ok(name.to_uppercase()),
        "snake_case" => Ok(to_snake(name)),
        "kebab-case" => Ok(to_snake(name).replace('_', "-")),
        "SCREAMING_SNAKE_CASE" => Ok(to_snake(name).to_uppercase()),
        other => Err(format!(
            "unsupported serde rename_all rule `{other}`; teach `apply_rename_all` about it"
        )),
    }
}

// ---------------------------------------------------------------------------
// Rust type to TypeScript type
// ---------------------------------------------------------------------------

fn is_registered(name: &str) -> bool {
    TYPE_SOURCES.iter().any(|(n, _)| *n == name)
}

/// Map a Rust type onto its wire spelling.
///
/// A field's optionality comes from its serde attributes. Within a collection,
/// `None` occupies a slot and serializes as `null` instead.
fn ts_type(ty: &syn::Type) -> Result<String, String> {
    ts_type_inner(ty, false)
}

fn ts_type_inner(ty: &syn::Type, in_collection: bool) -> Result<String, String> {
    let syn::Type::Path(path) = ty else {
        return Err("only a path type can appear in an event payload".into());
    };
    let seg = path
        .path
        .segments
        .last()
        .ok_or_else(|| "empty type path".to_string())?;
    let name = seg.ident.to_string();
    let args: Vec<&syn::Type> = match &seg.arguments {
        syn::PathArguments::AngleBracketed(a) => a
            .args
            .iter()
            .filter_map(|a| match a {
                syn::GenericArgument::Type(t) => Some(t),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let arg = |i: usize| -> Result<&syn::Type, String> {
        args.get(i)
            .copied()
            .ok_or_else(|| format!("`{name}` needs a type argument at position {i}"))
    };
    match name.as_str() {
        "Option" if in_collection => Ok(format!("({} | null)", ts_type(arg(0)?)?)),
        "Option" | "Box" => ts_type_inner(arg(0)?, in_collection),
        "Vec" => Ok(format!("{}[]", ts_type_inner(arg(0)?, true)?)),
        "HashMap" | "BTreeMap" => Ok(format!("Record<string, {}>", ts_type_inner(arg(1)?, true)?)),
        "String" | "str" => Ok("string".into()),
        "bool" => Ok("boolean".into()),
        "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" | "f32"
        | "f64" => Ok("number".into()),
        // Each serializes to a string, so the frontend reads them as one.
        "Uuid" | "DateTime" | "ContextCeiling" => Ok("string".into()),
        "Value" | "JsonValue" => Ok("unknown".into()),
        other if is_registered(other) => Ok(other.to_string()),
        other => Err(format!(
            "`{other}` reaches the wire but is not in TYPE_SOURCES. Register it with the \
             file that declares it, or the frontend cannot be told what it is"
        )),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn parse_source(repo_root: &Path, rel: &str) -> syn::File {
    let path = SOURCE_ROOTS
        .iter()
        .map(|root| repo_root.join(root).join(rel))
        .find(|candidate| candidate.exists())
        .unwrap_or_else(|| {
            panic!(
                "cannot find {rel} under any source root ({})",
                SOURCE_ROOTS.join(", ")
            )
        });
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    syn::parse_file(&text).unwrap_or_else(|e| panic!("cannot parse {}: {e}", path.display()))
}

fn parse_fields(
    owner: &str,
    fields: &syn::Fields,
    container_rename_all: Option<&str>,
) -> Result<Vec<Field>, String> {
    let syn::Fields::Named(named) = fields else {
        if matches!(fields, syn::Fields::Unit) {
            return Ok(Vec::new());
        }
        return Err(format!(
            "`{owner}` uses a tuple shape; the wire needs named fields"
        ));
    };
    let mut out = Vec::new();
    for f in &named.named {
        let attrs = serde_attrs(&f.attrs);
        if attrs.skip {
            continue;
        }
        if attrs.flatten {
            return Err(format!(
                "`{owner}` flattens a field; the emitter cannot inline it"
            ));
        }
        let ident = f
            .ident
            .as_ref()
            .ok_or_else(|| format!("`{owner}` has an unnamed field"))?
            .to_string();
        let name = match &attrs.rename {
            Some(r) => r.clone(),
            None => apply_rename_all(&ident, container_rename_all)?,
        };
        let ts = match FIELD_TYPE_OVERRIDES
            .iter()
            .find(|(o, fname, _)| *o == owner && *fname == name)
        {
            Some((_, _, over)) => (*over).to_string(),
            None => ts_type(&f.ty).map_err(|e| format!("{owner}.{name}: {e}"))?,
        };
        let stripped = STRIPPED_FIELDS
            .iter()
            .any(|(v, fname)| *v == owner && *fname == name);
        out.push(Field {
            name,
            ts_type: ts,
            // The wire omits a key whenever serde may skip it, and an old row
            // predates any field carrying a `default`. Both read as absent.
            optional: attrs.has_default || attrs.skip_serializing_if || stripped,
            doc: doc_of(&f.attrs),
        });
    }
    Ok(out)
}

fn parse_enum(item: &syn::ItemEnum) -> Result<TypeDef, String> {
    let container = serde_attrs(&item.attrs);
    if container.content.is_some()
        || item.variants.iter().any(|v| {
            let attrs = serde_attrs(&v.attrs);
            !attrs.skip && attrs.untagged
        })
    {
        return Err(format!(
            "`{}` uses an unsupported enum representation",
            item.ident
        ));
    }
    let rename_all = container.rename_all.as_deref();
    let doc = doc_of(&item.attrs);
    let name = item.ident.to_string();
    if container.untagged {
        let mut members = Vec::new();
        for variant in &item.variants {
            if serde_attrs(&variant.attrs).skip {
                continue;
            }
            let syn::Fields::Unnamed(fields) = &variant.fields else {
                return Err(format!("`{name}` requires untagged newtype variants"));
            };
            let field = fields
                .unnamed
                .first()
                .filter(|_| fields.unnamed.len() == 1)
                .ok_or_else(|| format!("`{name}` requires untagged newtype variants"))?;
            members
                .push(ts_type(&field.ty).map_err(|e| format!("{name}::{}: {e}", variant.ident))?);
        }
        let ts_type = if members.is_empty() {
            "never".to_string()
        } else {
            members.join(" | ")
        };
        return Ok(TypeDef::Alias { ts_type, doc });
    }
    let all_unit = item
        .variants
        .iter()
        .all(|v| matches!(v.fields, syn::Fields::Unit));
    if all_unit && container.tag.is_none() {
        let mut values = Vec::new();
        for v in &item.variants {
            let attrs = serde_attrs(&v.attrs);
            if attrs.skip {
                continue;
            }
            values.push(match &attrs.rename {
                Some(r) => r.clone(),
                None => apply_rename_all(&v.ident.to_string(), rename_all)?,
            });
        }
        return Ok(TypeDef::StringUnion { values, doc });
    }
    let mut variants = Vec::new();
    let mut external = Vec::new();
    for v in &item.variants {
        let attrs = serde_attrs(&v.attrs);
        if attrs.skip {
            continue;
        }
        let wire = match &attrs.rename {
            Some(r) => r.clone(),
            None => apply_rename_all(&v.ident.to_string(), rename_all)?,
        };
        let variant = Variant {
            fields: parse_fields(&format!("{name}::{wire}"), &v.fields, rename_all)?,
            name: wire,
            doc: doc_of(&v.attrs),
        };
        if container.tag.is_some() {
            variants.push(variant);
        } else {
            external.push((variant, matches!(v.fields, syn::Fields::Unit)));
        }
    }
    Ok(match container.tag {
        Some(tag) => TypeDef::TaggedUnion { tag, variants, doc },
        None => TypeDef::ExternalUnion {
            variants: external,
            doc,
        },
    })
}

pub fn enum_variant_names(repo_root: &Path, name: &str) -> BTreeSet<String> {
    let (_, rel) = TYPE_SOURCES
        .iter()
        .find(|(registered, _)| *registered == name)
        .unwrap_or_else(|| panic!("unregistered enum {name}"));
    parse_source(repo_root, rel)
        .items
        .into_iter()
        .find_map(|item| match item {
            syn::Item::Enum(item) if item.ident == name => Some(
                item.variants
                    .iter()
                    .map(|variant| variant.ident.to_string())
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing enum {name} in {rel}"))
}

fn parse_named_type(src: &Path, name: &str, rel: &str) -> Result<TypeDef, String> {
    let file = parse_source(src, rel);
    for item in &file.items {
        match item {
            syn::Item::Enum(e) if e.ident == name => {
                if name == "ContextProducer" {
                    return Ok(TypeDef::Alias {
                        ts_type: "string".to_string(),
                        doc: doc_of(&e.attrs),
                    });
                }
                return parse_enum(e);
            }
            syn::Item::Struct(s) if s.ident == name => {
                let container = serde_attrs(&s.attrs);
                if container.transparent {
                    let syn::Fields::Unnamed(unnamed) = &s.fields else {
                        return Err(format!(
                            "`{name}` is #[serde(transparent)] but not a single-field tuple struct"
                        ));
                    };
                    let fields: Vec<_> = unnamed.unnamed.iter().collect();
                    let [only] = fields.as_slice() else {
                        return Err(format!(
                            "`{name}` is #[serde(transparent)] but does not have exactly one field"
                        ));
                    };
                    return Ok(TypeDef::Alias {
                        ts_type: ts_type(&only.ty)?,
                        doc: doc_of(&s.attrs),
                    });
                }
                return Ok(TypeDef::Interface {
                    fields: parse_fields(name, &s.fields, container.rename_all.as_deref())?,
                    doc: doc_of(&s.attrs),
                });
            }
            _ => {}
        }
    }
    Err(format!(
        "`{name}` is registered against {rel} but is not declared there"
    ))
}

/// Variant names `ThreadEvent::is_persisted` reports as transient.
///
/// Read from the source rather than restated, so the union split and the
/// runtime predicate cannot disagree. The function is one `!matches!`, and a
/// reshaping this cannot read fails the generator by name.
fn parse_transient_names(src: &Path) -> BTreeSet<String> {
    let file = parse_source(src, EVENT_IMPL_SOURCE);
    for item in &file.items {
        let syn::Item::Impl(imp) = item else { continue };
        for it in &imp.items {
            let syn::ImplItem::Fn(f) = it else { continue };
            if f.sig.ident != "is_persisted" {
                continue;
            }
            return f
                .block
                .stmts
                .iter()
                .find_map(|s| match s {
                    syn::Stmt::Expr(e, _) => macro_self_paths(e),
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!("`is_persisted` no longer wraps one `matches!` over `Self::` paths")
                });
        }
    }
    panic!("`is_persisted` not found in {EVENT_IMPL_SOURCE}");
}

/// Peel wrappers off an expression, then collect the `Self::X` names its macro
/// arms mention.
fn macro_self_paths(expr: &syn::Expr) -> Option<BTreeSet<String>> {
    match expr {
        syn::Expr::Unary(u) => macro_self_paths(&u.expr),
        syn::Expr::Paren(p) => macro_self_paths(&p.expr),
        syn::Expr::Group(g) => macro_self_paths(&g.expr),
        syn::Expr::Macro(m) => {
            let tokens: Vec<proc_macro2::TokenTree> = m.mac.tokens.clone().into_iter().collect();
            let mut out = BTreeSet::new();
            for w in tokens.windows(4) {
                let is_self = matches!(&w[0], proc_macro2::TokenTree::Ident(i) if *i == "Self");
                let colons = matches!(&w[1], proc_macro2::TokenTree::Punct(p) if p.as_char() == ':')
                    && matches!(&w[2], proc_macro2::TokenTree::Punct(p) if p.as_char() == ':');
                if is_self && colons {
                    if let proc_macro2::TokenTree::Ident(i) = &w[3] {
                        out.insert(i.to_string());
                    }
                }
            }
            (!out.is_empty()).then_some(out)
        }
        _ => None,
    }
}

fn load_ir(src: &Path) -> Ir {
    let mut types = BTreeMap::new();
    for (name, rel) in TYPE_SOURCES {
        let def = parse_named_type(src, name, rel).unwrap_or_else(|e| panic!("{e}"));
        types.insert((*name).to_string(), def);
    }

    let file = parse_source(src, EVENT_SOURCE);
    let item = file
        .items
        .iter()
        .find_map(|i| match i {
            syn::Item::Enum(e) if e.ident == "ThreadEvent" => Some(e),
            _ => None,
        })
        .expect("`ThreadEvent` not found in event.rs");
    let container = serde_attrs(&item.attrs);
    assert_eq!(
        container.tag.as_deref(),
        Some("type"),
        "`ThreadEvent` must stay internally tagged on `type`; the frontend narrows on it"
    );
    let rename_all = container.rename_all.as_deref();
    let mut variants = Vec::new();
    for v in &item.variants {
        let attrs = serde_attrs(&v.attrs);
        let name = match &attrs.rename {
            Some(r) => r.clone(),
            None => apply_rename_all(&v.ident.to_string(), rename_all).unwrap(),
        };
        let fields = parse_fields(&name, &v.fields, rename_all).unwrap_or_else(|e| panic!("{e}"));
        variants.push(Variant {
            name,
            fields,
            doc: doc_of(&v.attrs),
        });
    }

    Ir {
        types,
        variants,
        transient: parse_transient_names(src),
        regenerate: parse_regenerate(src),
    }
}

/// The value of the core crate's `REGENERATE` constant, its one definition.
fn parse_regenerate(src: &Path) -> String {
    parse_source(src, REGENERATE_SOURCE)
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Const(item) if item.ident == "REGENERATE" => match &*item.expr {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(value),
                    ..
                }) => Some(value.value()),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| panic!("no `REGENERATE` string constant in {REGENERATE_SOURCE}"))
}

// ---------------------------------------------------------------------------
// Emitting
// ---------------------------------------------------------------------------

fn emit_doc(out: &mut String, doc: &Doc, indent: &str) {
    let (mut lines, truncated) = doc.first_paragraph();
    if lines.is_empty() {
        return;
    }
    if truncated {
        lines.push(DOC_TRUNCATED_NOTE.to_string());
    }
    if lines.len() == 1 {
        out.push_str(&format!("{indent}/** {} */\n", lines[0]));
        return;
    }
    out.push_str(&format!("{indent}/** {}\n", lines[0]));
    for l in &lines[1..lines.len() - 1] {
        out.push_str(&format!("{indent} *  {l}\n"));
    }
    out.push_str(&format!("{indent} *  {} */\n", lines[lines.len() - 1]));
}

fn emit_field(out: &mut String, f: &Field, indent: &str) {
    emit_doc(out, &f.doc, indent);
    let q = if f.optional { "?" } else { "" };
    out.push_str(&format!("{indent}{}{q}: {};\n", f.name, f.ts_type));
}

/// Close the union just written: drop the trailing newline, add a semicolon.
fn close_union(out: &mut String) {
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push_str(";\n\n");
}

fn emit_supporting(out: &mut String, name: &str, def: &TypeDef) {
    match def {
        TypeDef::StringUnion { values, doc } => {
            emit_doc(out, doc, "");
            let body: Vec<String> = values.iter().map(|v| format!("'{v}'")).collect();
            out.push_str(&format!(
                "export type {name} =\n  | {};\n\n",
                body.join("\n  | ")
            ));
        }
        TypeDef::TaggedUnion { tag, variants, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} =\n"));
            for v in variants.iter().chain(legacy_variants(name).iter()) {
                emit_doc(out, &v.doc, "  ");
                if v.fields.is_empty() {
                    out.push_str(&format!("  | {{ {tag}: '{}' }}\n", v.name));
                    continue;
                }
                out.push_str(&format!("  | {{\n      {tag}: '{}';\n", v.name));
                for f in &v.fields {
                    emit_field(out, f, "      ");
                }
                out.push_str("    }\n");
            }
            close_union(out);
        }
        TypeDef::ExternalUnion { variants, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} =\n"));
            for (v, unit) in variants {
                emit_doc(out, &v.doc, "  ");
                if *unit {
                    out.push_str(&format!("  | '{}'\n", v.name));
                } else {
                    out.push_str(&format!("  | {{\n      '{}': {{\n", v.name));
                    for f in &v.fields {
                        emit_field(out, f, "        ");
                    }
                    out.push_str("      };\n    }\n");
                }
            }
            close_union(out);
        }
        TypeDef::Interface { fields, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export interface {name} {{\n"));
            for f in fields {
                emit_field(out, f, "  ");
            }
            out.push_str("}\n\n");
        }
        TypeDef::Alias { ts_type, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} = {ts_type};\n\n"));
        }
    }
}

/// Every field of one wire member: the Rust fields, then the API stamps, the
/// legacy fields, and the meta fields a variant does not already declare.
fn wire_fields(variant: &Variant) -> Vec<Field> {
    let mut fields = variant.fields.clone();
    let mut push = |name: &str, ts: &str, doc: &str| {
        if fields.iter().any(|f| f.name == name) {
            return;
        }
        fields.push(Field {
            name: name.to_string(),
            ts_type: ts.to_string(),
            optional: true,
            doc: Doc(vec![doc.to_string()]),
        });
    };
    for (v, name, doc) in STAMPED_FIELDS {
        if *v == variant.name {
            push(name, "boolean", doc);
        }
    }
    for (v, name, ts, doc) in LEGACY_FIELDS {
        if *v == variant.name {
            push(name, ts, doc);
        }
    }
    for (name, ts, doc) in META_FIELDS {
        push(name, ts, doc);
    }
    fields
}

fn emit_union(out: &mut String, name: &str, members: &[Variant]) {
    out.push_str(&format!("export type {name} =\n"));
    for v in members {
        emit_doc(out, &v.doc, "  ");
        let fields = wire_fields(v);
        out.push_str(&format!("  | {{\n      type: '{}';\n", v.name));
        for f in &fields {
            emit_field(out, f, "      ");
        }
        out.push_str("    }\n");
    }
    close_union(out);
}

fn legacy_variants(owner: &str) -> Vec<Variant> {
    LEGACY_VARIANTS
        .iter()
        .filter(|v| v.owner == owner)
        .map(|v| Variant {
            name: v.name.to_string(),
            doc: Doc(vec![v.doc.to_string()]),
            fields: v
                .fields
                .iter()
                .map(|(fname, ts)| Field {
                    name: fname.trim_end_matches('?').to_string(),
                    ts_type: (*ts).to_string(),
                    optional: fname.ends_with('?'),
                    doc: Doc::default(),
                })
                .collect(),
        })
        .collect()
}

fn generate_typescript(ir: &Ir) -> String {
    let mut out = String::new();
    out.push_str("// AUTO-GENERATED by crates/lucidos-wire-codegen. Do not edit by hand.\n");
    out.push_str(&format!("// Regenerate: {}\n", ir.regenerate));
    out.push_str("//\n");
    out.push_str("// The WIRE shape of a thread event: the Rust `ThreadEvent` variant, plus the\n");
    out.push_str("// `EventMeta` fields the bus merges in, plus the markers the snapshot\n");
    out.push_str("// endpoint stamps, minus the fields it strips. View models live in\n");
    out.push_str("// `store/types.ts` and consume these rather than re-spelling them.\n\n");

    let mut imports: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, module) in IMPORTED_TYPES {
        imports.entry(module).or_default().push(name);
    }
    for (module, names) in &imports {
        out.push_str(&format!(
            "import type {{ {} }} from '{module}';\n",
            names.join(", ")
        ));
    }
    out.push_str(&format!(
        "\nexport type {{ {} }};\n\n",
        IMPORTED_TYPES
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(", ")
    ));

    let imported: BTreeSet<&str> = IMPORTED_TYPES.iter().map(|(n, _)| *n).collect();
    for (name, def) in &ir.types {
        if imported.contains(name.as_str()) {
            continue;
        }
        emit_supporting(&mut out, name, def);
    }

    let persisted: Vec<Variant> = ir
        .variants
        .iter()
        .filter(|v| !ir.transient.contains(&v.name))
        .cloned()
        .chain(legacy_variants("ThreadEvent"))
        .collect();
    let transient: Vec<Variant> = ir
        .variants
        .iter()
        .filter(|v| ir.transient.contains(&v.name))
        .cloned()
        .collect();

    emit_union(&mut out, "ThreadEvent", &persisted);
    emit_union(&mut out, "TransientEvent", &transient);

    out.push_str("/** Every `ThreadEvent` discriminant, as a compile-time-checked object. The\n");
    out.push_str(" *  `satisfies` annotation is what makes the runtime set below provably\n");
    out.push_str(" *  exhaustive over the union. */\n");
    out.push_str("const THREAD_EVENT_TYPE_FLAGS = {\n");
    for v in &persisted {
        out.push_str(&format!("  {}: true,\n", v.name));
    }
    out.push_str("} satisfies Record<ThreadEvent['type'], true>;\n\n");
    out.push_str("/** Runtime-enumerable view of the union. TypeScript types are erased, so the\n");
    out.push_str(" *  union-coverage contract test reads this instead. */\n");
    out.push_str(
        "export const THREAD_EVENT_TYPE_NAMES: ReadonlySet<ThreadEvent['type']> = new Set(\n",
    );
    out.push_str("  Object.keys(THREAD_EVENT_TYPE_FLAGS) as ThreadEvent['type'][],\n");
    out.push_str(");\n");
    out
}

/// The wire types, read from the engine source under `repo_root`.
pub fn render(repo_root: &Path) -> String {
    generate_typescript(&load_ir(repo_root))
}

/// Every wire output file (thread-event wire plus REST/control modules under
/// `crates/lucidos-wire/src`), keyed by repo-relative path.
pub fn render_all(repo_root: &Path) -> BTreeMap<String, String> {
    let ir = load_ir(repo_root);
    let regenerate = ir.regenerate.clone();
    let mut files = BTreeMap::new();
    files.insert(WIRE_FILE.to_string(), generate_typescript(&ir));
    let rest_files = rest::render_wire_crate(repo_root, &regenerate)
        .unwrap_or_else(|e| panic!("wire codegen failed: {e}"));
    files.extend(rest_files);
    files
}

/// The wire name of every `ThreadEvent` variant the database keeps.
pub fn persisted_event_type_names(repo_root: &Path) -> BTreeSet<String> {
    let ir = load_ir(repo_root);
    ir.variants
        .into_iter()
        .map(|variant| variant.name)
        .filter(|name| !ir.transient.contains(name))
        .collect()
}

mod rest;

#[cfg(test)]
mod tests;
