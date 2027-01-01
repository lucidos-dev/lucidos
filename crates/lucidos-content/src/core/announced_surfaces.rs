//! The registry of **announced surfaces**: every place the engine stores
//! user-visible state, and how a mutation of it reaches everything else.
//!
//! ## Why this exists
//!
//! The `manage_repositories` agent tool once wrote a `repositories` row and
//! emitted nothing. The durable `repo_names` projection never got an entry and
//! the SSE arm that reloads every client's repository list never fired, so an
//! agent-registered repo stayed invisible until a page reload. The row write and
//! its announcement had drifted apart because the announcement lived at the call
//! site, and the new call site forgot it.
//!
//! Adding the emit to that one tool was not the fix. The fix was moving the emit
//! *into the write path* so no caller can skip it, and this registry is what
//! keeps that true for every other surface: it names each one, says how its
//! mutations are announced, and is checked by the tests in
//! `announced_surfaces_tests.rs`. A new table, or a raw write in a module that
//! does not own one, fails a test instead of shipping.
//!
//! ## The three classifications
//!
//! - [`Announcement::Announced`] carries the real guarantee. The owning module
//!   emits, and every mutator a caller can reach emits with it, so the write and
//!   the announcement are one operation.
//! - [`Announcement::Projection`] is the downstream case. The table materializes
//!   an event stream that was already announced upstream, so its writes are the
//!   *result* of an announcement rather than something needing one.
//! - [`Announcement::Silent`] is engine-internal state nothing observes, with the
//!   reason stated inline so the next person re-decides instead of
//!   re-discovering.
//!
//! The guarantee is about **reachability**, not atomicity: the row commits in
//! its own transaction and the emit follows through `emit_or_log`, the same
//! fire-and-forget contract every `SystemEvent` emitter in the engine uses. See
//! `RepositoryStore`'s type doc for what that costs and why it is the right
//! trade.
//!
//! ## Migrations are outside this, deliberately
//!
//! The scan reads `.rs` only, so a `.sql` migration that writes an announced
//! table is invisible to it. As of 2026-08-01, eleven do: seeding the builtin
//! models, disabling superseded ones, renaming a preference key, repairing
//! OAuth credential auth types.
//!
//! That is safe, and not merely tolerated. `sqlx::migrate!()` runs inside
//! `LucidosEngine::new_inner` **before the `EventBus` is constructed** (both are in
//! `engine_impl/construction.rs`, migrator first) and long before the API
//! serves, so there is no bus to emit on and no client to tell. Every consumer
//! reads the post-migration state on its first load. A backup restore does not
//! weaken this: it deliberately runs NO migrations, leaving them to the engine
//! the gateway spawns afterwards (`core::backup::restore_archive_into`).
//!
//! Stated here rather than left implicit, because an unstated scope limit reads
//! as a stronger guarantee than the tests actually give.

/// A reachable writer that deliberately does not announce, with the reason. Kept
/// per surface rather than as a global list so the justification sits next to
/// the surface it applies to.
///
/// **Announcing is the default, and this is the narrow exit from it.** Reach for
/// it only when emitting would be WRONG, never when it is merely inconvenient.
/// "No variant fits this yet" is a reason to ADD one, not to skip the event. A
/// new variant costs five match arms and a doc comment. A state change that
/// reaches nothing stays invisible to the timeline, to SSE and to every
/// trigger, permanently.
///
/// Every current entry is one of three shapes. The write is downstream of an
/// emit that already happened. It is a cascade the parent event already covers.
/// Or it records something the engine observed, not a decision a caller made.
pub struct ExemptWriter {
    /// The function name as it appears in the owning source file.
    pub function: &'static str,
    /// Why reaching this writer without an emit is correct. State what the
    /// write records and why every candidate event would misdescribe it.
    pub why: &'static str,
}

/// How mutations of a surface reach the rest of the system.
pub enum Announcement {
    /// The owning module emits these `SystemEvent`s from inside its write path.
    /// Every writer a caller outside the module can reach must emit, except the
    /// listed exemptions.
    Announced {
        events: &'static [&'static str],
        exempt: &'static [ExemptWriter],
    },
    /// The table materializes an already-announced event stream. Its writes are
    /// downstream of the announcement, not a state change needing one.
    Projection {
        /// What it is a projection of, for the reader.
        of: &'static str,
    },
    /// Deliberately unannounced engine-internal state.
    Silent { reason: &'static str },
}

/// A Postgres table and the source files allowed to write it.
pub struct TableRule {
    pub table: &'static str,
    /// Source paths relative to `crates/lucidos-engine/src`. A raw
    /// `INSERT INTO` / `UPDATE` / `DELETE FROM` for this table anywhere else is
    /// a test failure: a private writer is worthless if another module can write
    /// the same table behind its back.
    ///
    /// Empty means **nothing writes this table**, which the ownership scan then
    /// enforces as written. Only legal for a non-`Announced` surface: an
    /// announced one with no writer would be announcing nothing.
    pub owners: &'static [&'static str],
    pub announcement: Announcement,
}

/// A module that mutates the workspace `data/` tree, and how it announces.
/// The `data/` equivalent of [`TableRule`]: there is no table to key on, so the
/// unit is the module that owns the write.
pub struct DataWriterRule {
    /// Source path relative to `crates/lucidos-engine/src`.
    pub owner: &'static str,
    /// What the module writes, for the reader.
    pub writes: &'static str,
    pub announcement: Announcement,
}

/// Tables the engine creates at RUNTIME rather than in a migration, with the
/// reason. They still need a [`TABLES`] entry, but a migrated-but-unbooted
/// database will not have them, so the completeness check does not read their
/// absence as a stale registry entry.
pub const RUNTIME_CREATED_TABLES: &[(&str, &str)] = &[(
    "memory_entries",
    "the embedding column's dimension depends on the configured embedding \
     model, which is only known once the engine boots, so PgVectorStore \
     creates the table on first use instead of a migration fixing the width",
)];

/// Every table in the schema. Checked for completeness against
/// `information_schema.tables`, so a new migration cannot add an unclassified
/// table.
pub const TABLES: &[TableRule] = &[
    TableRule {
        table: "diagnostic_bundles",
        owners: &["engine/event_bus/diagnostic_bundles.rs"],
        announcement: Announcement::Announced {
            events: &["DiagnosticBundleReceived", "DiagnosticBundleDeleted"],
            exempt: &[ExemptWriter {
                function: "expire_diagnostic_bundles",
                why: "Previously announced inbox arrivals expire after the fixed 90-day retention window; immutable receipt events remain for deduplication.",
            }],
        },
    },
    TableRule {
        table: "diagnostic_drop_cursor",
        owners: &["api/diagnostic_drop.rs"],
        announcement: Announcement::Silent {
            reason: "Internal per-identity drop pagination cursor; imported reports announce DiagnosticBundleReceived.",
        },
    },
    TableRule {
        table: "internal_fault_receipts",
        owners: &["engine/event_bus/internal_faults.rs"],
        announcement: Announcement::Silent { reason: "Inbox retry identities are observations consumed alongside the deduplicated InternalFaultRecorded event, not user decisions." },
    },
    TableRule {
        table: "user_only_message_notices",
        owners: &["api/chat.rs", "api/user_only_messages.rs", "api/threads/delete.rs", "engine/thread_users.rs", "engine/user_only_message_delivery.rs"],
        announcement: Announcement::Silent { reason: "Delivery bookkeeping; recorded messages and notifications announce visible effects." },
    },
    TableRule {
        table: "user_only_message_dispatches",
        owners: &["engine/thread_users.rs", "scheduler/push.rs"],
        announcement: Announcement::Silent { reason: "Internal completion receipt for an announced notification." },
    },
    TableRule {
        table: "user_only_message_push_receipts",
        owners: &["ports/notifications/mod.rs"],
        announcement: Announcement::Silent { reason: "Internal transport receipts prevent replaying completed targets." },
    },
    TableRule {
        table: "snapshot_restore_boundary",
        owners: &["core/snapshot/boundary.rs"],
        announcement: Announcement::Silent {
            reason: "Observed verified external restore journal identity and archived event floor before dispatch; WorkspaceRestored announces completed settlement.",
        },
    },
    TableRule {
        table: "apply_all_batches",
        owners: &[
            "engine/apply_all_driver.rs",
            "engine/restore_boot_settlement.rs",
        ],
        announcement: Announcement::Announced {
            events: &["ApplyAllBatchStarted", "ApplyAllBatchCompleted"],
            exempt: &[],
        },
    },
    TableRule {
        table: "standing_applies",
        owners: &[
            "api/threads/delete.rs",
            "engine/restore_boot_settlement.rs",
            "engine/standing_apply.rs",
        ],
        announcement: Announcement::Announced {
            events: &[
                "StandingApplyArmed",
                "StandingApplyFired",
                "StandingApplyDropped",
            ],
            exempt: &[ExemptWriter {
                function: "delete_family_rows",
                why: "The thread-delete cascade, which ThreadsDeleted covers as \
                      the parent event. A StandingApplyDropped names a thread \
                      the reader can no longer open, and its `reason` field \
                      exists to tell the owner why their arm did not fire; \
                      here they deleted the thread themselves.",
            }],
        },
    },
    TableRule {
        table: "backup_origin",
        owners: &["core/backup/mod.rs", "core/snapshot/restore_database.rs"],
        announcement: Announcement::Silent {
            reason: "Internal identity used to scope backup retention. Backup run events \
                     announce the outcome.",
        },
    },
    TableRule {
        table: "backup_recipient",
        owners: &["core/backup/recipient.rs"],
        announcement: Announcement::Announced {
            events: &["BackupRecipientSet"],
            exempt: &[
                ExemptWriter {
                    function: "start_setup",
                    why: "A pending recipient seals nothing until the paste-back \
                          promotes it, and that promotion announces \
                          BackupRecipientSet.",
                },
                ExemptWriter {
                    function: "verify",
                    why: "An observation: the user proved they still hold the \
                          backup key. Nothing a backup seals with changes.",
                },
            ],
        },
    },
    TableRule {
        table: "browser_logins",
        owners: &["runtime/browser_state.rs"],
        announcement: Announcement::Silent {
            reason: "A record of which domains the headless browser has an \
                     authenticated session for. Engine-internal: no list \
                     surface, no projection, and nothing reloads on a change.",
        },
    },
    TableRule {
        table: "changes",
        owners: &["api/threads/delete.rs", "core/changes_projection.rs"],
        announcement: Announcement::Projection {
            of: "the change-lifecycle thread events, written through by \
                 event_bus_projection_thread in the same transaction as the \
                 thread_summaries update",
        },
    },
    TableRule {
        table: "permissions",
        owners: &[
            "api/threads/delete.rs",
            "engine/thread_events/permission/projection.rs",
        ],
        announcement: Announcement::Projection {
            of: "PermissionGranted, PermissionSpent, PermissionRestored, PermissionRevoked, ChangeApplied \
                 and PermissionGrantsChanged, written through by the thread and \
                 system projections in the event transaction. ThreadsDeleted \
                 covers deletion of the family's thread grants",
        },
    },
    TableRule {
        table: "guided_origin_credentials",
        owners: &["core/credentials/origin.rs"],
        announcement: Announcement::Silent {
            reason: "Which credentials row the access guide made, per origin \
                     address. No list shows it, and the row itself announces \
                     through CredentialCreated and CredentialUpdated.",
        },
    },
    TableRule {
        table: "credentials",
        owners: &["core/credentials.rs", "core/credentials/origin.rs"],
        announcement: Announcement::Announced {
            events: &[
                "CredentialCreated",
                "CredentialUpdated",
                "CredentialDeleted",
            ],
            exempt: &[ExemptWriter {
                function: "insert_moved_secret",
                why: "Files a secret the boot step in secret_store::one_home \
                      moved here from email_accounts.password or \
                      mcp_servers.env. It runs before the EventBus exists, as \
                      a migration does, so there is no bus to emit on and no \
                      client to tell. Every consumer reads the moved rows on \
                      its first load.",
            }],
        },
    },
    TableRule {
        table: "device_aliases",
        owners: &["core/devices.rs"],
        announcement: Announcement::Projection {
            of: "DeviceHandedOver: DeviceStore::hand_over files the old id in \
                 the same transaction that moves the row, and its migration \
                 backfills every earlier hand-over from the events table",
        },
    },
    TableRule {
        table: "device_name_imports",
        owners: &["gateway_devices.rs"],
        announcement: Announcement::Silent {
            reason: "A one-time holding table for names the gateway now owns (ADR \
                     0825). The migration fills it and the boot hand-over empties \
                     it. The gateway logs the import, and the name a device shows \
                     does not change, so there is nothing to announce.",
        },
    },
    TableRule {
        table: "device_presence",
        owners: &["core/device_presence.rs"],
        announcement: Announcement::Projection {
            of: "DeviceVisible / DeviceHidden, applied by the EventBus as it \
                 handles them; a deleted device's row goes with the \
                 DeviceDeleted cascade",
        },
    },
    TableRule {
        table: "devices",
        owners: &["core/devices.rs"],
        announcement: Announcement::Announced {
            events: &[
                "DeviceRegistered",
                "DeviceRenamed",
                "DeviceAccessChanged",
                "DevicePushChanged",
                "DeviceDeleted",
                "DeviceHandedOver",
            ],
            exempt: &[ExemptWriter {
                function: "mark_seen",
                why: "Stamps last_seen_at when a device hides Lucidos, from the \
                      DeviceHidden projection. It records an observation, and \
                      it runs downstream of the DeviceHidden event, which SSE \
                      already carries. Every Device* event would misdescribe \
                      it: nothing was registered, renamed or deleted. The \
                      page-load refresh inside register is silent for the \
                      same reason.",
            }],
        },
    },
    TableRule {
        table: "email_accounts",
        owners: &["core/email.rs"],
        announcement: Announcement::Silent {
            reason: "No projection, no SSE consumer and no list route. An email \
                     account becomes user-visible only once its paired \
                     credential lands, and that write does emit \
                     CredentialCreated. Give this table its own events when a \
                     surface starts listing accounts directly.",
        },
    },
    TableRule {
        table: "environment_variables",
        owners: &["core/environment_variables.rs"],
        announcement: Announcement::Announced {
            events: &["EnvironmentVariableSet", "EnvironmentVariableDeleted"],
            exempt: &[],
        },
    },
    TableRule {
        table: "event_history_generation",
        owners: &[],
        announcement: Announcement::Silent {
            reason: "Database triggers advance this counter to invalidate cached event projections.",
        },
    },
    TableRule {
        table: "events",
        owners: &[
            "api/threads/delete.rs",
            "core/image_migration.rs",
            "core/store/oauth_history_repair.rs",
            "engine/event_bus/mod.rs",
        ],
        announcement: Announcement::Silent {
            reason: "The event log itself. EventBus::persist is the append path \
                     and is private; announcing an append would be circular. \
                     image_migration rewrites historical payloads in place, \
                     which is a data migration rather than a state change. \
                     ADR 0930 permits a bounded OAuth payload repair that invalidates cached history. \
                     api/threads/delete.rs is the one REMOVAL, and it is the \
                     exception ADR 0192 sanctions: the owner deleting their own \
                     thread. It announces ThreadsDeleted, which lands on the \
                     ops aggregate so no later delete can reach it.",
        },
    },
    TableRule {
        table: "hardened_branches",
        owners: &["api/threads/delete.rs", "engine/git_ops/harden_marker.rs"],
        announcement: Announcement::Silent {
            reason: "The per-branch hardening marker Apply reads to decide \
                     whether to run /harden synchronously. Build-gate \
                     bookkeeping consumed by one caller, never listed.",
        },
    },
    TableRule {
        table: "headless_blocked",
        owners: &["runtime/browser_state.rs"],
        announcement: Announcement::Silent {
            reason: "Domains the headless browser is blocked from. \
                     Engine-internal, same shape as browser_logins.",
        },
    },
    TableRule {
        table: "mcp_launch_approvals",
        owners: &["core/mcp_servers.rs"],
        announcement: Announcement::Announced {
            events: &["McpLaunchApproved"],
            exempt: &[ExemptWriter {
                function: "delete_row",
                why: "Removing a server deletes its approvals in the same \
                      statement. McpServerRemoved announces that removal.",
            }],
        },
    },
    TableRule {
        table: "mcp_servers",
        owners: &["core/mcp_servers.rs"],
        announcement: Announcement::Announced {
            events: &[
                "McpServerRegistered",
                "McpServerUpdated",
                "McpServerDisabledToolsChanged",
                "McpServerRemoved",
            ],
            exempt: &[
                ExemptWriter {
                    function: "move_env_into_credentials",
                    why: "The boot step in secret_store::one_home: it moves \
                          env values into credentials and leaves pointers. It \
                          runs before the EventBus exists, as a migration does, \
                          and changes no server's behavior, since each pointer \
                          resolves to the value it replaced.",
                },
                ExemptWriter {
                    function: "set_tools",
                    why: "Caches the tool manifest a live server just advertised, \
                      which is an observation rather than a decision anyone \
                      made. The only event that could carry it, \
                      McpServerUpdated, is documented as an auto-approve \
                      change, so emitting it would put a permission change \
                      nobody made on the timeline. The row's \
                      tools_observed_at stamp is the signal instead, and the \
                      MCP settings page reads it.",
                },
            ],
        },
    },
    TableRule {
        table: "memory_entries",
        owners: &[
            "api/threads/delete.rs",
            "engine/memory/rebuild.rs",
            "memory/pgvector.rs",
        ],
        announcement: Announcement::Silent {
            reason: "The derived vector index. Entries are rebuilt from the \
                     events and artifacts that were themselves announced; \
                     MemoryRebuildProgress and MemoryRebuildEnded cover the \
                     only user-visible operation on it. A thread delete removes the rows sourced \
                     to that thread's events, first and in the same \
                     transaction, because the events are the only way to find \
                     them; ThreadsDeleted carries the count.",
        },
    },
    TableRule {
        table: "models",
        owners: &["core/models.rs"],
        announcement: Announcement::Announced {
            events: &["ModelCreated", "ModelUpdated", "ModelDeleted"],
            exempt: &[],
        },
    },
    TableRule {
        table: "notification_reads",
        owners: &["ports/notifications/store.rs"],
        announcement: Announcement::Announced {
            events: &["NotificationRead", "NotificationsAllRead"],
            exempt: &[],
        },
    },
    TableRule {
        table: "notifications",
        owners: &[
            "api/threads/delete.rs",
            "engine/event_bus_projection_system.rs",
            "ports/notifications/store.rs",
        ],
        announcement: Announcement::Announced {
            events: &[
                "NotificationCreated",
                "NotificationRead",
                "NotificationsAllRead",
            ],
            exempt: &[
                ExemptWriter {
                    function: "update_system_projection",
                    why: "Materializes the NotificationCreated the emitter \
                          already announced. Emitting again from the projection \
                          would loop.",
                },
                ExemptWriter {
                    function: "insert_with_timestamp",
                    why: "Backdated insert reached only by the populate_memory \
                          dev seeding binary, which fabricates history rather \
                          than reporting a live change.",
                },
                ExemptWriter {
                    function: "delete_family_rows",
                    why: "The thread-delete cascade, which ThreadsDeleted covers \
                          as the parent event. NotificationRead is the wrong \
                          shape twice over: nobody read these, and the ones the \
                          user HAD read are removed too. The unread count moves \
                          on the client's own refresh, driven by the \
                          ThreadsDeleted arm in thread-sync.ts.",
                },
            ],
        },
    },
    TableRule {
        table: "oauth_accounts",
        owners: &["core/oauth.rs"],
        announcement: Announcement::Announced {
            events: &["OAuthAccountConnected", "OAuthAccountDeleted"],
            exempt: &[ExemptWriter {
                function: "update_tokens",
                why: "A token rotation refreshes an existing account in place. \
                      Nothing user-visible changed, and announcing every \
                      refresh would put an events row on the timeline each time \
                      a token neared expiry.",
            }, ExemptWriter {
                function: "split_joined_github_scopes",
                why: "A boot correction of how a past grant was spelled. The \
                      access itself did not change, and nobody chose anything.",
            }],
        },
    },
    TableRule {
        table: "claude_gateway_accounts",
        owners: &["llm/claude_gateway/account.rs"],
        announcement: Announcement::Announced {
            events: &[
                "ClaudeGatewaySignedIn",
                "ClaudeGatewaySignedOut",
                "ClaudeGatewayManagedSettingsChanged",
            ],
            exempt: &[ExemptWriter {
                function: "update_tokens",
                why: "A token refresh renews the same sign-in in place. \
                      Nothing user-visible changed, and announcing it would \
                      put an events row on the timeline every hour.",
            }],
        },
    },
    TableRule {
        table: "chatgpt_plan_accounts",
        owners: &["llm/chatgpt_plan/account.rs"],
        announcement: Announcement::Announced {
            events: &["ChatGptPlanSignedIn", "ChatGptPlanSignedOut"],
            exempt: &[
                ExemptWriter {
                    function: "registration",
                    why: "Mints the opaque host id the first time a sign-in \
                          begins. Nothing user-visible changed: the sign-in that \
                          follows announces, and an abandoned one leaves only an \
                          id that names no user.",
                },
                ExemptWriter {
                    function: "update_tokens",
                    why: "A token refresh renews the same sign-in in place. \
                          Nothing user-visible changed, and announcing it would \
                          put an events row on the timeline every hour.",
                },
            ],
        },
    },
    TableRule {
        table: "github_copilot_accounts",
        owners: &["llm/github_copilot/account.rs"],
        announcement: Announcement::Announced {
            events: &["GitHubCopilotSignedIn", "GitHubCopilotSignedOut"],
            exempt: &[],
        },
    },
    TableRule {
        table: "claude_gateway_telemetry_cursor",
        owners: &["llm/claude_gateway/telemetry/exporter.rs"],
        announcement: Announcement::Silent {
            reason: "The last event sequence the usage telemetry exporter sent \
                     or skipped. Delivery bookkeeping that only the exporter reads.",
        },
    },
    TableRule {
        table: "chat_ladder_upgrade_models",
        owners: &["runtime/chat_ladder.rs"],
        announcement: Announcement::Silent {
            reason: "The models a workspace had enabled, snapshotted by a migration \
                     for the one-time chat ladder upgrade, which empties it. The \
                     override it writes announces as PreferencesChanged.",
        },
    },
    TableRule {
        table: "pinned_apps",
        owners: &["core/pinned_apps.rs"],
        announcement: Announcement::Announced {
            events: &["PinnedAppPinned", "PinnedAppUnpinned"],
            exempt: &[
                ExemptWriter {
                    function: "delete_for_device",
                    why: "The cascade from DeviceStore::delete and \
                          DeviceStore::remove_one_off. The device is gone, \
                          and DeviceDeleted already tells every client to drop it; \
                          an unpin event per pinned app would be noise about a \
                          device that no longer exists.",
                },
                ExemptWriter {
                    function: "move_device",
                    why: "The cascade from DeviceStore::hand_over, which announces \
                          DeviceHandedOver. The pins themselves are unchanged; only \
                          the device id naming them moved, so a pin event per app \
                          would report a change nobody made.",
                },
            ],
        },
    },
    TableRule {
        table: "planned_branches",
        owners: &[
            "api/threads/delete.rs",
            "engine/git_ops/plan_marker.rs",
            "engine/plan_lifecycle.rs",
        ],
        announcement: Announcement::Silent {
            reason: "The per-branch plan marker the edit gate and Apply read. \
                     Build-gate bookkeeping, same shape as hardened_branches.",
        },
    },
    TableRule {
        table: "preferences",
        owners: &["core/devices.rs", "core/preferences.rs"],
        announcement: Announcement::Announced {
            events: &["PreferencesChanged"],
            exempt: &[
                ExemptWriter {
                    function: "set_silent",
                    why: "The guarded silent door for engine-internal keys \
                          (a PrefAccess::Engine catalog spec). It rejects any \
                          other key, so it cannot be used to write a \
                          user-visible preference quietly.",
                },
                ExemptWriter {
                    function: "compare_set_silent",
                    why: "The conditional write also accepts only PrefAccess::Engine keys. \
                          The release notice cursor uses it to avoid replacing a concurrent answer.",
                },
            ],
        },
    },
    TableRule {
        table: "raw_credential_grants",
        owners: &["core/raw_credential_grants.rs"],
        announcement: Announcement::Announced {
            events: &["RawCredentialAccessGranted", "RawCredentialAccessRevoked"],
            exempt: &[],
        },
    },
    TableRule {
        table: "push_log",
        owners: &["scheduler/push_test_log.rs"],
        announcement: Announcement::Silent {
            reason: "A diagnostic log of push delivery attempts, read only when \
                     debugging notification fan-out.",
        },
    },
    TableRule {
        table: "push_subscriptions",
        owners: &["core/devices.rs", "ports/notifications/mod.rs"],
        announcement: Announcement::Silent {
            reason: "The browser-issued Web Push endpoint for a device. The \
                     user-visible half of that state is devices.push_enabled, \
                     which does announce via DevicePushChanged; the endpoint \
                     itself is transport plumbing the browser rotates on its \
                     own.",
        },
    },
    TableRule {
        table: "app_kinds",
        owners: &["engine/event_bus_projection_system.rs"],
        announcement: Announcement::Projection {
            of: "AppDeleted, so the thread filter still lists a removed widget \
                 as a widget (ADR 0404)",
        },
    },
    TableRule {
        table: "repo_names",
        owners: &[
            "core/store/threads/backfill.rs",
            "engine/event_bus_projection_system.rs",
        ],
        announcement: Announcement::Projection {
            of: "RepositoryAdded, so a thread bound to a repo still resolves a \
                 label after the repo is unregistered",
        },
    },
    TableRule {
        table: "repositories",
        owners: &["core/repositories.rs"],
        announcement: Announcement::Announced {
            events: &["RepositoryAdded", "RepositoryRemoved"],
            exempt: &[],
        },
    },
    TableRule {
        table: "summary_tree_nodes",
        owners: &["engine/summary_tree/store.rs", "ports/memory.rs"],
        announcement: Announcement::Silent {
            reason: "Summary tree nodes, a derived index like memory_entries: \
                     every node is rebuilt from events that were themselves \
                     announced, and the memory views, recall tools and the \
                     summary tree browser only read them. A thread delete \
                     purges the family's nodes inside its own transaction, \
                     and ThreadsDeleted is the record of that.",
        },
    },
    TableRule {
        table: "summary_tree_scopes",
        owners: &["engine/summary_tree/store.rs", "ports/memory.rs"],
        announcement: Announcement::Silent {
            reason: "The compactor's durable progress: the newest event each \
                     summary tree reflects, and the workspace's ready flag. \
                     The progress is bookkeeping derived from the events. The \
                     flag's two writers announce from their callers, which \
                     hold the bus: the compactor emits TreeBackfillCompleted \
                     after setting it, and the consumer emits \
                     TreeBackfillReset after clearing a set one.",
        },
    },
    TableRule {
        table: "trigger_crons",
        owners: &[],
        announcement: Announcement::Silent {
            reason: "The pre-event-sourcing trigger table, kept alive only by \
                     the migration chain that renamed scheduled_tasks to it. \
                     The scheduler reads it once at startup, replays each row \
                     as a TriggerCreated event, then DROPs it, so a running \
                     workspace has no such table and nothing ever writes one. \
                     Announcing happens on the replayed events.",
        },
    },
    TableRule {
        table: "thread_input_chains",
        owners: &["api/threads/delete.rs", "engine/thread_events/input_order.rs"],
        announcement: Announcement::Silent {
            reason: "Admission bookkeeping (ADR 0449): the last input sequence \
                     each page admitted to each thread. No client reads it. \
                     The input it admits is announced by its own \
                     MessageReceived or UserQuestionAnswered.",
        },
    },
    TableRule {
        table: "parked_hook_starts",
        owners: &[
            "engine/event_bus/parked_hook_start.rs",
            "engine/chat/process/run.rs",
            "engine/chat/process/parked_hook_starts.rs",
        ],
        announcement: Announcement::Silent {
            reason: "Continuation state for a hook card. The shared question and starter events announce the user's changes.",
        },
    },
    TableRule {
        table: "draft_submissions",
        owners: &["engine/event_bus_projection_system.rs"],
        announcement: Announcement::Projection {
            of: "DraftSubmissionAccepted, atomically with compose consumption and queue membership",
        },
    },
    TableRule {
        table: "thread_queue",
        owners: &[
            "api/threads/delete.rs",
            "engine/event_bus_projection_system.rs",
        ],
        announcement: Announcement::Projection {
            of: "the ThreadQueued / ThreadQueueAdmitted / ThreadQueueDropped / \
                 ThreadQueueCompleted stream the queue emits as it decides",
        },
    },
    TableRule {
        table: "thread_turn_states",
        owners: &[
            "engine/event_bus/turn_state.rs",
            "engine/event_bus/turn_state_backfill.rs",
        ],
        announcement: Announcement::Projection {
            of: "thread events that mark turn activity, requests and completion",
        },
    },
    TableRule {
        table: "open_tool_calls",
        owners: &[
            "engine/event_bus/turn_state.rs",
            "engine/event_bus/turn_state_backfill.rs",
        ],
        announcement: Announcement::Projection {
            of: "ToolCalled and ToolResult events, paired within each thread",
        },
    },
    TableRule {
        table: "thread_messages",
        owners: &[],
        announcement: Announcement::Projection {
            of: "MessageReceived and ResponseGenerated rows in events, maintained by Postgres triggers for thread search",
        },
    },
    TableRule {
        table: "thread_summaries",
        owners: &[
            "api/threads/delete.rs",
            "api/threads_compose.rs",
            "core/changes_projection.rs",
            "core/image_migration.rs",
            "core/store/oauth_history_repair.rs",
            "core/store/threads/backfill.rs",
            "core/store/threads/compose.rs",
            "engine/agent_recovery/has_diff.rs",
            "engine/agent_recovery/recovery.rs",
            "engine/event_bus/mod.rs",
            "engine/event_bus/parent_callback.rs",
            "engine/event_bus/parked_hook_start.rs",
            "engine/event_bus_projection_keep_alive.rs",
            "engine/event_bus_projection_propagation.rs",
            "engine/event_bus_projection_system.rs",
            "engine/event_bus_projection_thread.rs",
            "engine/session_seed.rs",
            "../../lucidos-engine-bin/src/main.rs",
        ],
        announcement: Announcement::Projection {
            of: "the events table. Every column is derived from an event that \
                 was already broadcast: a ThreadEvent, or McpServerStopped and \
                 McpServerRemoved for enabled_mcp_servers. The compose columns \
                 are announced by the ThreadComposeChanged each writer emits. \
                 The reconcile and backfill writers repair drift in that \
                 derivation rather than introducing new state. OAuth history repair masks the stored first-message preview. \
                 keep_alive_turn \
                 spans a cache keep-alive run, from after its PromptInjected \
                 anchor to its keep-alive CodingAgentIdled. \
                 cache_keep_alive_status projects CacheKeepAliveStatusChanged, \
                 and cache_keep_alive_off_at the CacheKeepAliveTurnedOff and \
                 CacheKeepAliveTurnedOn pair. archivable_sub_thread_count \
                 is recounted after commit from the descendants' columns \
                 those events wrote, and each moved row is rebroadcast.",
        },
    },
    TableRule {
        table: "vapid_keys",
        owners: &["scheduler/push.rs"],
        announcement: Announcement::Silent {
            reason: "The workspace's Web Push signing keypair, generated once \
                     on first use. A transport secret, not a decision anyone \
                     made.",
        },
    },
    TableRule {
        table: "webhook_deliveries",
        owners: &["core/webhook_deliveries.rs"],
        announcement: Announcement::Silent {
            reason: "The nonce ledger a delivery writes with its event. Holds \
                     no payload, is listed nowhere, and its only reader is the \
                     next delivery. What a delivery DID is the pinned domain \
                     event it emitted, which announces already; a second event \
                     per arrival would describe the mechanism rather than a \
                     state change anyone made.",
        },
    },
    TableRule {
        table: "webhooks",
        owners: &["core/webhooks.rs"],
        announcement: Announcement::Announced {
            events: &["WebhookCreated", "WebhookUpdated", "WebhookDeleted"],
            exempt: &[
                ExemptWriter {
                    function: "record_accepted",
                    why: "Stamps when a delivery last verified, and ends any \
                          refusal run. An observation rather than a decision. \
                          The delivery already emitted the hook's own pinned \
                          domain event, and WebhookUpdated would put an edit \
                          nobody made on the timeline. What the run ADDS up to \
                          does announce, through WebhookDeliveriesRecovered, \
                          which the scheduler emits after reading these rows.",
                },
                ExemptWriter {
                    function: "record_refused",
                    why: "Stamps when a delivery was last turned away, and \
                          adds it to the refusal run. Same shape as \
                          record_accepted: a public endpoint receives \
                          thousands of unsigned probes, and each one would be \
                          a timeline row. The run's VERDICT announces instead, \
                          as WebhookDeliveriesRefused, once per fault rather \
                          than once per arrival.",
                },
            ],
        },
    },
    TableRule {
        table: "workspace_path_relocations",
        owners: &["core/workspace_relocation.rs"],
        announcement: Announcement::Silent {
            reason: "Records the historical event boundary once path rebasing commits.",
        },
    },
];

/// Every module that mutates the workspace `data/` tree. Unlike a table there is
/// nothing to key the scan on, so the unit is the owning module: a reachable
/// function in one of these that touches the filesystem must announce.
pub const DATA_WRITERS: &[DataWriterRule] = &[
    DataWriterRule {
        owner: "core/artifacts.rs",
        writes: "the data/ git store (artifacts, config, knowhow, plugin files, event hooks)",
        announcement: Announcement::Announced {
            events: &[
                "ArtifactCreated",
                "ArtifactUpdated",
                "ArtifactDeleted",
                "EventHookRemoved",
            ],
            exempt: &[
                ExemptWriter {
                    function: "new",
                    why: "Creates the store's own root directory and the \
                          workspace .gitignore at boot. Infrastructure, not a \
                          user-visible artifact.",
                },
                ExemptWriter {
                    function: "write_artifact",
                    why: "The private raw writer. Unreachable from outside the \
                          module, which is exactly the property that forces \
                          callers through write_and_commit.",
                },
                ExemptWriter {
                    function: "write_batch_and_commit",
                    why: "A bulk import (git clone) lands hundreds of files as \
                          ONE user action, and its caller announces one \
                          RepositoryImported for the batch. An entity event per \
                          file would flood the timeline and re-index each file \
                          separately. Tracked in docs/temporary-measures.md: \
                          the batch should take a WriteAnnouncement too.",
                },
                ExemptWriter {
                    function: "resolve_collision_free_path",
                    why: "Probes for a free filename; the write that follows is \
                          the caller's write_and_commit, which announces.",
                },
            ],
        },
    },
    DataWriterRule {
        owner: "core/apps.rs",
        writes: "data/apps/<id>/",
        announcement: Announcement::Announced {
            events: &["AppCreated", "AppUpdated", "AppDeleted"],
            exempt: &[
                ExemptWriter {
                    function: "new",
                    why: "Creates the apps root directory at boot. \
                          Infrastructure, not an app.",
                },
                ExemptWriter {
                    function: "delete_file_and_commit",
                    why: "Removing one file from an app is not an app lifecycle \
                          change. The caller (engine/tools/files.rs) decides \
                          whether the deletion killed the app, by checking \
                          whether it took manifest.json with it.",
                },
            ],
        },
    },
];
