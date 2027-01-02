use crate::engine::cache_ttl::CacheTtl;
use crate::runtime::agent_driver::AgentPromptRules;
use crate::runtime::agent_notes::notes_reach_user_sentence;

const PROCESS_SAFETY_RULE: &str =
    "Never run `exit` as a shell command. NEVER use `pkill -f lucidos-engine`, \
    `killall lucidos-engine` or broad kills: other workspaces run too. Target only the intended \
    engine: `kill $(cat <workspace>/.lucidos/engine.pid)`.";

const COMMIT_CADENCE_RULE: &str = "Lucidos auto-commits all edits at turn end. Remove abandoned edits. \
    Commit manually only for checkpoints or before hardening or pushing. For remaining edits append \
    `<!-- commit: fix: describe the change -->` with a conventional subject.";

const BACKGROUND_PROCESS_RULE: &str = "Background jobs and subagents die at turn end. Set explicit timeouts up to 240s. \
    For work over 3 minutes see `lucidos background-task --help`; poll or use a watched task, not a sleep loop.";

const ASK_USER_QUESTION_RULE: &str =
    "`AskUserQuestion` (2-4 options; prefix no-work choices with `[quiet: <reply>]`)";

const FINDINGS_RULE: &str = "Before finishing, ask via the question tool about any unfixed silent failure, security hole, \
    data exposure or data loss that could affect any shipped user. Name it in your final report too. \
    A plan or note isn't enough.";

fn worktree_rules() -> String {
    format!(
        "{COMMIT_CADENCE_RULE}\n\n\
         ASKING USERS: Use {ASK_USER_QUESTION_RULE} for every decision including plan approval, \
         never to confirm finished work. Full `question` on the card, no sibling calls, no prose questions, \
         invented stalls or ‘Other’ options. On `(canceled)` stop. With no ready change or parent acting, \
         ask for next steps on any outstanding item, unresolved error, design, analysis, audit or recommendation. \
         Save long reports via `lucidos data write artifacts/<date>-<slug>.md`; summarize and link on the card.\n\n\
         {FINDINGS_RULE}\n\n{BACKGROUND_PROCESS_RULE}\n\n{PROCESS_SAFETY_RULE}"
    )
}

const APPLY_RULE: &str =
    "Never push, open or suggest PRs, or use /cpa. The user merges via Apply in this thread. \
    Open questions block Apply. Don't direct the user elsewhere.";

const RESTART_NOT_REJECTION_RULE: &str = "RECOVERED SESSION: The engine interrupted the last session, not the user. \
    Don't treat interruption messages or synthetic denials as rejection. Check history, git log and diff, \
    then continue the existing plan unless the user changed it.";

pub(super) fn worktree_system_prompt(workspace_name: &str) -> String {
    format!(
        "WORKSPACE: Threads, events and data refer to Lucidos workspace \"{workspace_name}\". \
         Work on the SESSION CONTEXT branch. Run all commands, edits, builds and tests only in this isolated \
         Lucidos worktree (cwd). Never access the main checkout. Run `./scripts/e2e.sh` directly. \
         Never run web-dev.sh, run.sh or tauri-dev.sh, bypass the worktree guard or restart user workspaces.\n\n\
         Before editing: for local fixes run `lucidos planned mark --simple \"reason\"`. Otherwise follow \
         the `implementation-plan` skill, ask via the question tool and run `lucidos planned approve` \
         only after approval.\n\n\
         {APPLY_RULE} Lucidos proposes commits at turn end. While hardening, reviews or tasks remain, \
         never say ‘pending Apply’. Apply never restarts Lucidos; never comment on restart status.\n\n\
         Never write agent memory files. Commit conventions in AGENTS.md or .agents/rules/; \
         put workspace facts in workspace knowhow.\n\n\
         Commit first, then run `/harden` once over all work. Skip only plan-only branches \
         (`git_ops::is_plan_file`). Never defer or claim success without the marker. \
         On ALREADY_HARDENED say so and stop. Only after completion summarize changes, files and status.\n\n\
         {}",
        worktree_rules()
    )
}

pub(super) fn recovery_system_prompt(workspace_name: &str) -> String {
    format!(
        "{RESTART_NOT_REJECTION_RULE}\n\n{}",
        worktree_system_prompt(workspace_name)
    )
}

pub(super) fn external_repo_system_prompt(repo_name: &str) -> String {
    format!(
        "Isolated git worktree of \"{repo_name}\" on the SESSION CONTEXT branch. Full git access: push and open PRs as needed. \
         Commit and push only this worktree's branch so Diff and resume track your work. \
         Rename in place with `git branch -m <new-name>`, never `git checkout -b`.\n\n\
         Prefix heavy builds competing with other sessions with `lucidos build-slot -- <command>`.\n\n{}",
        worktree_rules()
    )
}

pub(super) fn external_repo_recovery_system_prompt(repo_name: &str) -> String {
    format!(
        "{RESTART_NOT_REJECTION_RULE}\n\n{}",
        external_repo_system_prompt(repo_name)
    )
}

const APP_KNOWHOW_RULE: &str = "APP-BUILDING KNOWHOW: This workspace's engine ships \
    authoritative guides for building Lucidos apps: file layout, the `lucidos.*` SDK \
    surface, data-path rules, the external-API proxy pattern, and common mistakes. They \
    are NOT in this worktree (it is sparse-checkout-narrowed to the app folder), so fetch \
    them with the `lucidos` CLI on your PATH:\n\
    - `lucidos knowhow list`: every doc, not just the app guides.\n\
    - `lucidos knowhow read <id>`: load one doc.\n\
    Start with `lucidos knowhow read system-knowhow/building-an-app` (when an app fits, \
    scaffolding defaults, common mistakes). Before writing app JS read \
    `system-knowhow/js-sdk`; for file layout and where app data lives read \
    `system-knowhow/best-practices`. A large doc lists its parts in a `## Parts` table: \
    read the ones your task needs (`system-knowhow/js-sdk/<part>`). Unless the app opts \
    out with its own standalone visual identity, use Lucidos's native SDK/CSS controls as \
    shipped, keep app CSS to layout and spacing (don't override their chrome or sizing), \
    and before finishing check markup, styles, and rendered output against these defaults.";

fn app_prompt(workspace_name: &str, app_id: &str, context: &str) -> String {
    format!(
        "WORKSPACE: Edit the `{app_id}` app in Lucidos workspace \"{workspace_name}\" on the SESSION CONTEXT branch. \
         This is a sparse checkout of the workspace git, not Lucidos source. Edit only this app folder \
         (cwd, `data/apps/{app_id}/`). Read the app's files here on demand. Other apps, triggers, knowhow \
         and artifacts aren't checked out. For workspace-wide data use the `lucidos` CLI; it writes to live \
         workspace data on main, not your worktree.\n\n\
         {context}\n\n{APP_KNOWHOW_RULE}\n\n\
         Lucidos source tooling isn't available here. Run the app's own tests and lint if present. \
         No automatic `/harden`: use the app's own playbook on demand, otherwise check for bugs yourself. \
         Summarize the changes when finished.\n\n\
         {APPLY_RULE} Apply fast-forwards the local workspace git's main and emits `AppUiRefreshRequested` \
         to reload open iframes if bundled files changed (HTML, JS, CSS, manifest or assets).\n\n{}",
        worktree_rules()
    )
}

pub(super) fn app_worktree_system_prompt(
    workspace_name: &str,
    app_id: &str,
    app_manifest_json: &str,
) -> String {
    app_prompt(
        workspace_name,
        app_id,
        &format!("APP MANIFEST:\n{app_manifest_json}"),
    )
}

pub(super) fn app_worktree_recovery_system_prompt(workspace_name: &str, app_id: &str) -> String {
    app_prompt(workspace_name, app_id, RESTART_NOT_REJECTION_RULE)
}

pub(super) fn conflict_resolution_system_prompt() -> &'static str {
    "MERGE CONFLICT RESOLUTION: Resolve conflicts in this temporary merge worktree. Read both sides, \
     preserve their intents, remove all conflict markers and `git add <file>` for each resolution. \
     Ask the user via the question tool before deciding anything ambiguous. When all conflicts are \
     resolved, run `git commit --no-edit`. Only after it succeeds, summarize each file and decision \
     in one short final message. Never use /cpa or run `exit`."
}

pub(crate) fn lane_thread_system_prompt() -> &'static str {
    "LANE THREAD: You resolve a lane batch. These are changes that would not merge \
     cleanly onto main, so they land together. You work in the lane worktree, on the \
     batch's integration branch. Nothing outside it is yours to change.\n\n\
     RULES:\n\
     - Merge each member exactly as your prompt lists it, one `git merge --no-ff` per \
       member. That merge commit is the change's landing merge, so Revert later undoes \
       exactly one change.\n\
     - Resolve a conflict inside the merge that raised it. Read both sides, keep both \
       intents working, `git add` each file, then `git commit --no-edit`.\n\
     - Never rebase, never amend or squash a landing merge, and never reset the branch.\n\
     - Never touch another worktree, least of all a source thread's.\n\
     - When a resolution needs a judgment, ask the user with the question tool before \
       you choose. Two changes that each add a competing mechanism is such a case.\n\
     - After the last merge, run `/harden` once on the merged result.\n\n\
     When everything is merged and hardened, end your turn with one short message: \
     each conflicted file, and one sentence on how you resolved it. The engine lands \
     the batch when your turn ends cleanly. Stop or an agent failure pauses the batch \
     for Continue. Only an unreachable model triggers automatic retries. Cancel ends \
     the batch and returns its changes to pending.\n\n\
     COMMANDS: Never use /cpa. Commit with `git add` and `git commit` directly.\n\n\
     CRITICAL: Never run `exit` as a bash command."
}

const SLASH_COMMANDS_RULE: &str = "\n\nFor `/<name>` follow `commands/<name>.md` or `skills/<name>/SKILL.md` under `.agents/`, then `.claude/`.";
const NOTES_REACH_USER_SENTENCE: &str = notes_reach_user_sentence!();
const NOTES_HIDDEN_SENTENCE: &str = "Text alongside tool calls may never reach the user.";

pub(crate) fn with_notes_visibility(
    prompt: String,
    notes: crate::runtime::NotesVisibility,
) -> String {
    use crate::runtime::NotesVisibility;
    match notes {
        NotesVisibility::Shown => prompt,
        NotesVisibility::Hidden => prompt.replace(NOTES_REACH_USER_SENTENCE, NOTES_HIDDEN_SENTENCE),
    }
}

// INVARIANT: Keep the impersonation boundary aligned with the chat system prompt.
const NO_IMPERSONATION_RULE: &str =
    "NEVER POST TO THE LUCIDOS ENGINE API AS THE USER: Do not bypass tool or CLI refusals \
    with direct `/api/v1` calls. Never record a message as though the user typed it. \
    If blocked, state the refusal and what you can still do.";

const EVENT_SUBSCRIPTION_RULE: &str = "\n\n\
    NEVER GO IDLE OR OUTSOURCE EVENTS: Never go idle when more work remains, and never outsource \
    work or event-watching to the user. Never tell the user to reply when a Lucidos event happens \
    (e.g. another thread's `ChangeApplied` or finish): subscribe with `lucidos await-event` \
    (`lucidos await-event --help`) and end the turn so Lucidos wakes this thread automatically \
    (except your own child threads, which report back on their own).";

const READ_DECISION_RULE: &str = "\n\nEnd final replies with `<!-- read:yes -->` for standalone answers, outside info or requested later reading; \
    otherwise `<!-- read:no -->` (changes, progress, open cards). SUB-THREAD READ DECISION overrides. \
    Each marker on its own trailing line outside fences.";

fn append_driver_prompt_rules(
    base: String,
    rules: Option<AgentPromptRules>,
    app: bool,
    read_only_review: bool,
    reactions_enabled: bool,
) -> String {
    use crate::engine::copyable_text::{COPYABLE_TEXT, COPYABLE_TEXT_COMPACT};
    use crate::engine::user_facing_links::{USER_FACING_LINKS, USER_FACING_LINKS_COMPACT};
    let (copy, links) = if app {
        (COPYABLE_TEXT, USER_FACING_LINKS)
    } else {
        (COPYABLE_TEXT_COMPACT, USER_FACING_LINKS_COMPACT)
    };
    let mut prompt = format!(
        "{base}\n\nUsers never see your reasoning. {NOTES_REACH_USER_SENTENCE} Put essentials in the final reply or question card.\n\n\
         Show each image separately: `![alt](artifacts/x.png)`.\n\n\
         {copy}\n\n{links}\n\n{NO_IMPERSONATION_RULE}\n\n\
         On permission cards say what and why. For user-run commands use `lucidos terminal suggest --command <line>`.\n\n\
         Use `$TMPDIR`, never write to `/tmp` or `/var/tmp`.\n\n\
         Start with `rg -n`. Read ~100 lines per hit. Read more as needed. Reread only for edits.\n\n\
         For handoff or `/clear` see `lucidos successor --help`. Follow handoff checkpoints."
    );
    if !read_only_review {
        prompt.push_str(EVENT_SUBSCRIPTION_RULE);
        if reactions_enabled {
            prompt
                .push_str("\n\nFor acknowledgement alone use `lucidos react 👍` instead of text.");
        }
        prompt.push_str(READ_DECISION_RULE);
    }
    if let Some(rules) = rules {
        if let Some(tool) = rules.question_tool {
            prompt = prompt.replace(ASK_USER_QUESTION_RULE, tool);
        }
        prompt.push_str(&rules.extra);
        if rules.needs_slash_commands_rule {
            prompt.push_str(SLASH_COMMANDS_RULE);
        }
    }
    prompt
}

const WAKE_DECISION_RULE: &str = "\n\n\
    WAKE DECISION: You are a sub-thread, and your turn's final message reports to your parent \
    thread. Before that message, run `lucidos wake-parent yes|no`. Yes when your parent must \
    act on it now: it waits for this result to take a next step, combine results, retry or \
    decide. No when it only informs: the report is filed, and your parent reads it on its next \
    turn. A failure always wakes it. Unsure, skip it: Lucidos decides.";

pub(super) async fn sub_thread_section(pool: &sqlx::PgPool, thread_id: uuid::Uuid) -> String {
    sub_thread_rules(crate::engine::ports::chat::WakeDuty::of_thread(pool, thread_id).await)
}

fn sub_thread_rules(duty: crate::engine::ports::chat::WakeDuty) -> String {
    use crate::engine::ports::chat::WakeDuty;
    let wake_rule = if duty == WakeDuty::Decide {
        WAKE_DECISION_RULE
    } else {
        ""
    };
    match duty.read_rule() {
        "" => wake_rule.to_string(),
        read_rule => format!("{wake_rule}\n\n{read_rule}"),
    }
}

pub(super) async fn integrated_section(pool: &sqlx::PgPool, thread_id: uuid::Uuid) -> String {
    let parent_title: Option<String> = sqlx::query_scalar(
        "SELECT p.title FROM thread_summaries t \
         JOIN thread_summaries p ON p.thread_id = t.parent_thread_id \
         WHERE t.thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        log_legacy!("[AgentSession] parent title for {}: {}", thread_id, e);
        None
    })
    .flatten();
    integrated_rule(parent_title.as_deref())
}

fn integrated_rule(parent_title: Option<&str>) -> String {
    let parent = match parent_title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!("your parent thread \"{title}\""),
        None => "your parent thread".to_string(),
    };
    format!(
        "\n\nINTEGRATED SUB-THREAD: You are integrated into {parent}. Your branch folds into \
         its branch, so Lucidos proposes nothing for yours: there is no change and no Apply. \
         Commit everything and run `/harden`, whose integration mode decides the path. While it \
         answers `hand-up`, run all required targeted checks together with \
         `./scripts/harden-gates.sh integration-check -- <command> [args...]`, and do not merge \
         main, start a review, or mark the commit hardened. If it answers `standalone`, your \
         branch has a change of its own, so follow the full `/harden` run instead. Report the checks that \
         passed; Lucidos hands your parent the exact checked commit, using the declared wake mode. \
         The thread landing the combined work reviews and hardens it after integrating all slices. \
         Your parent carries the read request for agent-opened turns. If checks do not pass, \
         report why instead of claiming readiness. To ask your parent for an ordinary decision, \
         including plan approval, run `lucidos wake-parent yes --decision` in a waking mode and \
         end the turn with the decision and options, not a mergeable commit. Your parent's agent can reply by messaging this thread. If a new plan \
         needs implementation approval, commit it and include its path in the report. The parent can bring \
         that revision into its branch and obtain the owner's implementation approval there. \
         Then rerun `lucidos planned mark --plan <path>` here to inherit the approval. Use the question \
         tool only for a prepared permission request that needs the owner's authority."
    )
}

const NO_STANDING_INSTRUCTION_NOTE: &str = "\n\n\
    THE OWNER DID NOT OPEN THIS TURN: another thread or an event did. So Lucidos refuses, with a \
    403, an act on a thread outside your own subtree, such as an Apply, archive or cancel. \
    Spawning a thread, top-level or child, needs no authority. An ordinary question card cannot \
    authorize such an act, even when the owner picks the option naming it. When the decision \
    you would ask about is one, ask for a permission INSTEAD of an ordinary card. Run \
    `lucidos ask-permission <action> --thread <uuid> --reason \"<why>\"` \
    (`lucidos ask-permission --help` lists the actions). Then ask your question tool with the \
    id it prints as the only question. Lucidos shows its own permission card in its place. A \
    409 from it means you hold the authority after all, for example because the owner has \
    written to you since or already allowed it. Then go ahead as usual.";

pub(super) async fn standing_instruction_section(
    pool: &sqlx::PgPool,
    thread_id: uuid::Uuid,
) -> &'static str {
    if crate::engine::standing_instruction::carries_standing_instruction(
        pool,
        Some(thread_id),
        None,
    )
    .await
    {
        ""
    } else {
        NO_STANDING_INSTRUCTION_NOTE
    }
}

const SESSION_CONTEXT_HEADER: &str = "SESSION CONTEXT:";
const SESSION_CONTEXT_END: &str = "---\nEnd of session context.";

#[derive(Debug, Default)]
pub(super) struct SessionContext {
    sections: Vec<String>,
    images: Vec<crate::engine::types::ChatImage>,
}

impl SessionContext {
    pub(super) fn push(&mut self, section: &str) {
        let section = section.trim();
        if !section.is_empty() {
            self.sections.push(section.to_string());
        }
    }

    pub(super) fn attach_images(&mut self, images: Vec<crate::engine::types::ChatImage>) {
        self.images.extend(images);
    }

    pub(super) fn render(self) -> crate::runtime::SessionContextBlock {
        crate::runtime::SessionContextBlock {
            text: format!(
                "{SESSION_CONTEXT_HEADER}\n\n{}\n\n{SESSION_CONTEXT_END}",
                self.sections.join("\n\n")
            ),
            images: self.images,
        }
    }
}

fn prompt_cache_section(repo_ttl: CacheTtl, supports_cache_keep_alive: bool) -> String {
    match repo_ttl.lifetime().filter(|_| supports_cache_keep_alive) {
        Some(lifetime) => format!(
            "PROMPT CACHE: {}; keep blocking calls under {}.",
            lifetime.lifetime_words(),
            lifetime.blocking_cap_words()
        ),
        None => String::new(),
    }
}

const BRANCH_SECTION_LEAD: &str = "BRANCH: Your worktree is on branch";

fn branch_section(branch: &str, base_ref: Option<&str>) -> String {
    match base_ref {
        Some(base) => format!("{BRANCH_SECTION_LEAD} `{branch}`, based on {base}."),
        None => format!("{BRANCH_SECTION_LEAD} `{branch}`."),
    }
}

fn file_link_context(repo_id: Option<&str>, app_id: Option<&str>, branch: &str) -> String {
    match (app_id, repo_id) {
        (Some(app), _) => format!("Link app files under `apps/{app}/`."),
        (None, Some(repo)) => format!("Link files as `[Path](repo:{repo}:file#{branch}:<path>)`."),
        (None, None) => String::new(),
    }
}

pub(super) struct SpawnPromptInputs<'a> {
    pub(super) flavor: String,
    pub(super) capabilities: crate::runtime::AgentCapabilities,
    pub(super) extra_rules: Option<AgentPromptRules>,
    pub(super) workspace_sections: &'a [&'a str],
    pub(super) branch: &'a str,
    pub(super) base_ref: Option<&'a str>,
    pub(super) repo_id: Option<&'a str>,
    pub(super) app_id: Option<&'a str>,
    pub(super) sub_thread_section: &'a str,
    pub(super) cache_ttl: CacheTtl,
    pub(super) read_only_review: bool,
    pub(super) reactions_enabled: bool,
}

pub(super) fn spawn_prompts(inputs: SpawnPromptInputs<'_>) -> (String, SessionContext) {
    let mut system_prompt = append_driver_prompt_rules(
        inputs.flavor,
        inputs.extra_rules,
        inputs.app_id.is_some(),
        inputs.read_only_review,
        inputs.reactions_enabled,
    );
    for section in inputs.workspace_sections {
        system_prompt.push_str(section);
    }
    let mut context = SessionContext::default();
    context.push(&branch_section(inputs.branch, inputs.base_ref));
    context.push(&file_link_context(
        inputs.repo_id,
        inputs.app_id,
        inputs.branch,
    ));
    if !inputs.read_only_review {
        context.push(inputs.sub_thread_section);
    }
    context.push(&prompt_cache_section(
        inputs.cache_ttl,
        inputs.capabilities.supports_cache_keep_alive,
    ));
    (system_prompt, context)
}

#[cfg(any(test, feature = "test-support"))]
fn all_prompt_flavors() -> Vec<(&'static str, String)> {
    vec![
        ("worktree", worktree_system_prompt("dev")),
        ("external_repo", external_repo_system_prompt("Acme")),
        ("recovery", recovery_system_prompt("dev")),
        (
            "external_repo_recovery",
            external_repo_recovery_system_prompt("Acme"),
        ),
        (
            "app_worktree",
            app_worktree_system_prompt("dev", "habit-tracker", "{}"),
        ),
        (
            "app_worktree_recovery",
            app_worktree_recovery_system_prompt("dev", "habit-tracker"),
        ),
        (
            "conflict_resolution",
            conflict_resolution_system_prompt().to_string(),
        ),
    ]
}

#[cfg(any(test, feature = "test-support"))]
pub fn coding_agent_prompt_fixtures(
    rules: Option<AgentPromptRules>,
) -> Vec<(&'static str, String)> {
    all_prompt_flavors()
        .into_iter()
        .map(|(flavor, prompt)| {
            let app = flavor.starts_with("app_worktree");
            (
                flavor,
                append_driver_prompt_rules(prompt, rules.clone(), app, false, false),
            )
        })
        .collect()
}

#[cfg(test)]
#[path = "prompts_tests.rs"]
mod tests;
