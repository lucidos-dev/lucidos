use crate::core::{CredentialStore, EmailStore, OAuthStore};
use crate::engine::types::AppContext;
use crate::engine::LucidosEngine;
use uuid::Uuid;

use super::workspace_prompt_footprint as footprint;
use crate::engine::child_limits::MAX_THREAD_DEPTH;

pub(super) struct ChatContextSections {
    pub file_list_context: String,
    pub profile_context: String,
    pub device_preferences_context: String,
    pub credentials_context: String,
    pub email_accounts_context: String,
    pub oauth_context: String,
    pub app_context_section: String,
    pub file_context_section: String,
    pub url_context_section: String,
    pub thread_depth_context: String,
}

pub(super) struct ChatContextInputs<'a> {
    pub classification: &'a crate::memory::QueryClassification,
    pub user_profile: &'a str,
    pub thread_id: Uuid,
    pub turn_anchor: Uuid,
    pub device_id: Option<&'a str>,
    pub app_context: Option<&'a AppContext>,
    pub file_context: Option<&'a str>,
    pub url_context: Option<&'a crate::engine::types::UrlContext>,
    pub parent_thread_id: Option<Uuid>,
}

#[easy_ext::ext(ContextSectionsExt)]
pub(crate) impl LucidosEngine {
    async fn build_chat_context_sections(
        &self,
        inputs: ChatContextInputs<'_>,
    ) -> ChatContextSections {
        let ChatContextInputs {
            classification,
            user_profile,
            thread_id,
            turn_anchor,
            device_id,
            app_context,
            file_context,
            url_context,
            parent_thread_id,
        } = inputs;
        let file_list_context = if !classification.needs_file_list {
            log_legacy!("[Chat] Skipping file list context (not needed for this query)");
            String::new()
        } else {
            let all_files = match self.artifact_manager.list_artifacts() {
                Ok(files) => files,
                Err(e) => {
                    log_legacy!("[Chat] Cannot list artifacts for the file-list section: {}. The turn goes out without it", e);
                    Vec::new()
                }
            };
            footprint::build_file_list_section(&all_files)
        };

        let profile_context = footprint::build_user_profile_section(user_profile);

        let device_preferences_context =
            crate::engine::agent_context::build_user_device_preferences_context_for_turn(
                &self.pool,
                thread_id,
                Some(turn_anchor),
                device_id,
            )
            .await
            .render();

        let credentials_context = if classification.needs_credentials {
            self.credentials_section().await
        } else {
            log_legacy!("[Chat] Skipping stored credentials context (not needed for this query)");
            self.builtin_proxies_section().await
        };
        let email_accounts_context =
            footprint::build_email_accounts_section(&self.email_accounts_for_prompt().await);
        let oauth_context =
            footprint::build_oauth_accounts_section(&self.oauth_accounts_for_prompt().await);

        let app_context = app_context.filter(|ctx| {
            let traversal = crate::core::is_path_traversal(&ctx.app_id);
            if traversal {
                log_legacy!(
                    "[Chat] Ignoring app context with a path-traversal app id: {}",
                    ctx.app_id
                );
            }
            !traversal
        });
        let app_context_section = if let Some(ctx) = app_context {
            let app_name = self
                .app_manager
                .get_app(&ctx.app_id)
                .ok()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| ctx.app_id.clone());

            let knowhow_listing = footprint::build_app_knowhow_listing(
                &ctx.app_id,
                &self.app_knowhow_summaries(&ctx.app_id),
            );

            active_app_ui_section(&app_name, &ctx.app_id, &knowhow_listing)
        } else {
            String::new()
        };

        let file_context_section = if let Some(path) = file_context {
            active_file_context_section(path)
        } else {
            String::new()
        };

        let url_context_section = if let Some(ctx) = url_context {
            let title_line = ctx
                .title
                .as_deref()
                .map(|t| format!("Title: {}\n", t))
                .unwrap_or_default();
            if ctx.content.trim().is_empty() {
                format!(
                    "[ACTIVE URL CONTEXT]\n\
The user currently has a webpage open in the browser panel.\n\
URL: {}\n\
{}\
Page content could not be extracted. If the user asks about this page, use browse_url or web_search to retrieve its content.\n\
[END URL CONTEXT]",
                    ctx.url, title_line
                )
            } else {
                let content = if ctx.content.len() > 100_000 {
                    &ctx.content[..ctx.content.floor_char_boundary(100_000)]
                } else {
                    &ctx.content
                };
                format!(
                    "[ACTIVE URL CONTEXT]\n\
The user currently has a webpage open in a side panel and may be asking about its content.\n\
URL: {}\n\
{}\
--- Page Content ---\n\
{}\n\
--- End Page Content ---\n\
[END URL CONTEXT]",
                    ctx.url, title_line, content
                )
            }
        } else {
            String::new()
        };

        let thread_depth_context = if let Some(pid) = parent_thread_id {
            let parent_depth: Result<Option<i32>, _> =
                sqlx::query_scalar("SELECT depth FROM thread_summaries WHERE thread_id = $1")
                    .bind(pid)
                    .fetch_optional(&self.pool)
                    .await;
            let depth: i32 = match parent_depth {
                Ok(Some(d)) => d + 1,
                Ok(None) => 1,
                Err(e) => {
                    log_legacy!(
                        "[Chat] Failed to query parent thread depth for context: {}",
                        e
                    );
                    1
                }
            };

            child_thread_context(
                depth,
                crate::engine::turn_end::wake_decision::WakeDuty::of_thread(&self.pool, thread_id)
                    .await,
            )
        } else if self.is_home_thread_for_context(thread_id).await {
            HOME_THREAD_CONTEXT.to_string()
        } else {
            String::new()
        };

        ChatContextSections {
            file_list_context,
            profile_context,
            device_preferences_context,
            credentials_context,
            email_accounts_context,
            oauth_context,
            app_context_section,
            file_context_section,
            url_context_section,
            thread_depth_context,
        }
    }
}

fn app_knowhow_summaries_in(
    workspace: &std::path::Path,
    app_id: &str,
) -> Vec<crate::core::KnowhowSummary> {
    if crate::core::is_path_traversal(app_id) {
        return Vec::new();
    }
    crate::core::KnowhowStore::load_summaries(
        &crate::core::agent_sandbox::FileAccessCheck::for_workspace(workspace),
        &workspace
            .join(crate::core::APPS_DIR)
            .join(app_id)
            .join("knowhow"),
        crate::core::KnowhowListDepth::FilesOnly,
    )
}

fn child_thread_context(
    depth: i32,
    duty: crate::engine::turn_end::wake_decision::WakeDuty,
) -> String {
    let remaining = MAX_THREAD_DEPTH - depth;
    let guidance = if remaining <= 0 {
        "You are at maximum thread depth. Do ALL work directly — no sub-threading available."
            .to_string()
    } else if remaining == 1 {
        "You have 1 level of sub-threading remaining. Use it only if absolutely necessary — strongly prefer doing work directly.".to_string()
    } else {
        format!("You have {} levels of sub-threading remaining. Prefer doing work directly; only delegate truly independent parallel tasks.", remaining)
    };
    let read_rule = match duty.read_rule() {
        "" => String::new(),
        rule => format!("\n{rule}"),
    };
    format!(
        "[THREAD CONTEXT]\n\
         You are a child thread at depth {} (max {}).\n\
         {}{}\n\
         [END THREAD CONTEXT]",
        depth, MAX_THREAD_DEPTH, guidance, read_rule
    )
}

const HOME_THREAD_CONTEXT: &str = "[THREAD CONTEXT]\n\
     This is the workspace's home thread, where the user talks to you by \
     default. It never ends, and nobody can archive or delete it.\n\
     START A THREAD FOR WORK. Here this replaces SPAWN SPARINGLY's default of \
     doing the work yourself. Its cap, and never one thread per list item, \
     still hold. Answer a question or a quick lookup yourself. A conversation \
     that needs the user's answers, such as the setup interview, stays here. \
     Give anything more (research, a draft, a multi-step task) its own thread: \
     run_thread, or run_coding_agent when the user asked for a code change. \
     Work then runs in parallel, and this thread stays free for the user's \
     next message.\n\
     Work the user reads goes in relation='top': no report comes back here, so \
     this thread pays no re-entry and keeps no filed report. Spawn a child only \
     when you will act on its result. A child started here defaults to wake_mode \
     'no-wake': its clean report is filed for your next turn. Pass 'wake' when \
     you need the result to continue, or 'wake-when-all-done' to combine \
     several. A no-wake child's failure is filed too: the child shows it.\n\
     NAME THE READER in a child's prompt. wake_mode only sets when you hear. \
     'Report to me' keeps a routine result, nothing found included, out of the \
     user's Review. A no-wake report wakes nobody, so an answer the user waits \
     for needs 'wake', or a prompt that says 'The user reads this thread'. For \
     a batch, such as overnight checks, say 'Report to me' and pass \
     'wake-when-all-done', or start one 'wake' child that runs the rest. Then \
     give the user ONE combined report and ask for that to be read.\n\
     From here follow_up_child_thread reaches ANY thread in this workspace, \
     coding-agent threads included, not only your own children. A thread you did \
     not spawn reports to its own parent, so read its reply later with \
     query_events and its thread_id.\n\
     An owner button on another thread (Apply, Archive, a permission card) is \
     yours to press only while the user's words in this turn ask for it.\n\
     [END THREAD CONTEXT]";

#[easy_ext::ext(ContextSectionInputsExt)]
pub(crate) impl LucidosEngine {
    async fn is_home_thread_for_context(&self, thread_id: Uuid) -> bool {
        crate::engine::home_thread::is_home_thread(&self.pool, thread_id)
            .await
            .unwrap_or_else(|e| {
                log_legacy!("[Chat] Could not read whether {} is home: {}", thread_id, e);
                false
            })
    }

    async fn credentials_section(&self) -> String {
        footprint::build_credentials_section(
            &self.stored_credentials_for_prompt().await,
            &self.builtin_proxies_section().await,
        )
    }

    fn app_knowhow_summaries(&self, app_id: &str) -> Vec<crate::core::KnowhowSummary> {
        app_knowhow_summaries_in(&self.workspace_path, app_id)
    }

    async fn builtin_proxies_section(&self) -> String {
        match self.proxy_port() {
            Some(port) => port.render_builtin_proxies_block(&self.clone_arc()).await,
            None => String::new(),
        }
    }

    async fn stored_credentials_for_prompt(&self) -> Vec<crate::core::CredentialInfo> {
        CredentialStore::list(&self.pool).await.unwrap_or_else(|e| {
            log_legacy!("[Chat] Cannot list credentials for the prompt: {}. The turn goes out as if none were configured", e);
            Vec::new()
        })
    }

    async fn email_accounts_for_prompt(&self) -> Vec<crate::core::EmailAccountInfo> {
        EmailStore::list(&self.pool).await.unwrap_or_else(|e| {
            log_legacy!("[Chat] Cannot list email accounts for the prompt: {}. The turn goes out as if none were configured", e);
            Vec::new()
        })
    }

    async fn oauth_accounts_for_prompt(&self) -> Vec<crate::core::OAuthAccountInfo> {
        OAuthStore::list(&self.pool).await.unwrap_or_else(|e| {
            log_legacy!("[Chat] Cannot list OAuth accounts for the prompt: {}. The turn goes out as if none were connected", e);
            Vec::new()
        })
    }
}

const ANCHOR_DEFAULT_RULE: &str = " This is a DEFAULT, not a restriction — you \
can still do anything the user clearly asks (edit another app, work on Lucidos \
the product itself, run a workspace task) when their request names a different \
target. But don't jump to the Lucidos product source for a request that fits \
what's open: words that also name Lucidos's own UI (\"logo\", \"mark\", \
\"Conversation\", \"Canvas\", \"panes\", \"thread\") routinely appear in the \
user's own app or site content — which may itself be about Lucidos — so they \
are NOT by themselves a signal to read or edit Lucidos's source code. When the \
target is genuinely unclear, default to what's open and switch only if the user \
indicates otherwise.";

fn active_app_ui_section(app_name: &str, app_id: &str, knowhow_listing: &str) -> String {
    format!(
        "[ACTIVE APP UI]\n\
        The user has the '{name}' app UI open. \
        App files are at data/apps/{id}/. \
        Use list_files and read_file to inspect the app's files as needed.\n\
        DEFAULT TO THIS APP: Treat this app as the default subject of the \
        user's request — especially for UI/copy/visual tweaks (text, wording, \
        a label, a tooltip, a logo, layout, styling). Make the change in this \
        app's files (data/apps/{id}/, or the artifact/site this app \
        manages).{anchor}\n\
        {knowhow}\
        [END ACTIVE APP UI]",
        name = app_name,
        id = app_id,
        anchor = ANCHOR_DEFAULT_RULE,
        knowhow = knowhow_listing
    )
}

fn active_file_context_section(path: &str) -> String {
    format!(
        "[ACTIVE FILE CONTEXT]\n\
The user currently has the file '{path}' open in a preview window. \
They may be asking about or wanting to modify this file. \
Keep this in mind when interpreting their request.\n\
DEFAULT TO THIS FILE: Treat this file as the default subject of the user's \
request — especially for UI/copy/visual tweaks (text, wording, a label, a \
tooltip, a logo, styling). Edit THIS file.{anchor}\n\
[END FILE CONTEXT]",
        path = path,
        anchor = ANCHOR_DEFAULT_RULE
    )
}

#[cfg(test)]
mod tests {
    use super::super::workspace_prompt_footprint::{
        build_app_knowhow_listing, build_knowhow_section,
    };
    use super::{
        active_app_ui_section, active_file_context_section, app_knowhow_summaries_in,
        child_thread_context, HOME_THREAD_CONTEXT,
    };
    use crate::core::knowhow::KnowhowDirs;
    use crate::core::KnowhowStore;
    use crate::engine::thread_events::WakeMode;
    use crate::engine::turn_end::wake_decision::WakeDuty;
    use std::path::Path;

    const BODY_MARKER: &str = "BODY-TEXT-THAT-MUST-NOT-BE-INJECTED";

    fn doc(name: &str, description: &str, body: &str) -> String {
        format!(
            "---\nname: {}\ndescription: {}\n---\n{}\n",
            name, description, body
        )
    }

    fn app_workspace(app_id: &str, docs: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("data/knowhow")).expect("local knowhow dir");
        for (rel, text) in docs {
            let path = dir.path().join("data/apps").join(app_id).join("knowhow");
            let path = path.join(rel);
            std::fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
        }
        dir
    }

    fn two_doc_workspace() -> tempfile::TempDir {
        let reach = doc("Reach metrics", "Where the numbers come from.", "Body.");
        let deep = doc("Deep dive", "The long version.", "Body.");
        app_workspace(
            "habit-tracker",
            &[("reach-metrics.md", &reach), ("deep-dive.md", &deep)],
        )
    }

    fn fixture_dirs(ws: &Path) -> KnowhowDirs {
        KnowhowDirs {
            access: crate::core::agent_sandbox::FileAccessCheck::for_workspace(ws),
            shared: None,
            local: ws.join("data/knowhow"),
            apps: Some(ws.join("data/apps")),
            triggers: None,
        }
    }

    fn render(ws: &Path, app_id: &str, app_name: &str) -> String {
        let summaries = app_knowhow_summaries_in(ws, app_id);
        let listing = build_app_knowhow_listing(app_id, &summaries);
        active_app_ui_section(app_name, app_id, &listing)
    }

    fn listed_ids(section: &str) -> Vec<String> {
        section
            .lines()
            .filter(|line| line.starts_with("- **"))
            .filter_map(|line| line.split_once("(id: `"))
            .filter_map(|(_, rest)| rest.split_once('`'))
            .map(|(id, _)| id.to_string())
            .collect()
    }

    #[test]
    fn app_ui_section_anchors_on_open_app_without_forbidding_other_work() {
        let section = active_app_ui_section("Site publisher", "site-publisher", "");
        assert!(section.contains("[ACTIVE APP UI]"));
        assert!(section.contains("'Site publisher'"));
        assert!(section.contains("data/apps/site-publisher/"));
        assert!(section.contains("DEFAULT TO THIS APP"));
        assert!(section.contains("a tooltip"));
        assert!(
            section.contains("NOT by themselves a signal to read or edit Lucidos's source code")
        );
        assert!(section.contains("DEFAULT, not a restriction"));
        assert!(section.contains("work on Lucidos the product itself"));
    }

    #[test]
    fn home_starts_a_thread_for_work_and_answers_questions_itself() {
        assert!(HOME_THREAD_CONTEXT.contains("START A THREAD FOR WORK"));
        assert!(HOME_THREAD_CONTEXT.contains("replaces SPAWN SPARINGLY's default"));
        assert!(HOME_THREAD_CONTEXT.contains("never one thread per list item"));
        assert!(HOME_THREAD_CONTEXT.contains("Answer a question or a quick lookup yourself"));
        assert!(HOME_THREAD_CONTEXT.contains("the setup interview, stays here"));
        assert!(HOME_THREAD_CONTEXT.contains("run_thread, or run_coding_agent"));
    }

    #[test]
    fn home_knows_its_children_default_to_no_wake() {
        assert!(HOME_THREAD_CONTEXT.contains("defaults to wake_mode 'no-wake'"));
        assert!(HOME_THREAD_CONTEXT.contains("Pass 'wake' when you need the result"));
        assert!(HOME_THREAD_CONTEXT.contains("'wake-when-all-done' to combine several"));
        assert!(HOME_THREAD_CONTEXT.contains("A no-wake child's failure is filed too"));
    }

    #[test]
    fn home_names_the_reader_and_pairs_it_with_a_wake_mode() {
        for clause in [
            "NAME THE READER in a child's prompt",
            "wake_mode only sets when you hear",
            "A no-wake report wakes nobody",
            "an answer the user waits for needs 'wake', or a prompt that says 'The user reads this \
             thread'",
            "say 'Report to me' and pass 'wake-when-all-done'",
            "give the user ONE combined report",
        ] {
            assert!(HOME_THREAD_CONTEXT.contains(clause), "missing {clause}");
        }
    }

    #[test]
    fn home_starts_work_the_user_reads_as_a_top_thread() {
        assert!(HOME_THREAD_CONTEXT.contains("Work the user reads goes in relation='top'"));
        assert!(HOME_THREAD_CONTEXT.contains("Spawn a child only when you will act on its result"));
    }

    #[test]
    fn file_context_section_anchors_on_open_file() {
        let section = active_file_context_section("artifacts/web/lucidos-me/index.html");
        assert!(section.contains("[ACTIVE FILE CONTEXT]"));
        assert!(section.contains("artifacts/web/lucidos-me/index.html"));
        assert!(section.contains("DEFAULT TO THIS FILE"));
        assert!(section.contains("Edit THIS file."));
        assert!(section.contains("DEFAULT, not a restriction"));
        assert!(
            section.contains("NOT by themselves a signal to read or edit Lucidos's source code")
        );
    }

    #[test]
    fn app_ui_section_omits_the_listing_when_the_app_has_no_knowhow() {
        let ws = app_workspace("habit-tracker", &[]);
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        assert!(section.contains("DEFAULT TO THIS APP"));
        assert!(!section.contains("load_knowhow"), "{section}");
        assert!(!section.contains("- **"), "{section}");
        assert_eq!(
            section,
            active_app_ui_section("Habit Tracker", "habit-tracker", "")
        );
    }

    #[test]
    fn app_ui_section_lists_every_knowhow_doc_by_id_name_and_description() {
        let ws = two_doc_workspace();
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        assert!(
            section.contains("Call load_knowhow with an id below"),
            "{section}"
        );
        assert!(
            section.contains(
                "- **Reach metrics** (id: `habit-tracker/reach-metrics`): \
                 Where the numbers come from."
            ),
            "{section}"
        );
        assert!(
            section.contains(
                "- **Deep dive** (id: `habit-tracker/deep-dive`): \
                 The long version."
            ),
            "{section}"
        );

        let listing_start = section.find("- **").expect("a bullet");
        let end = section.find("[END ACTIVE APP UI]").expect("closing marker");
        assert!(listing_start < end, "the listing sits inside the block");
    }

    #[test]
    fn a_doc_with_broken_frontmatter_is_skipped_rather_than_rendered() {
        let good = doc("Good", "A description.", "Body.");
        let ws = app_workspace(
            "habit-tracker",
            &[
                ("good.md", &good),
                (
                    "no-frontmatter.md",
                    "# Just a heading\n\nNo frontmatter here.\n",
                ),
                ("no-name.md", "---\ndescription: nameless\n---\nBody.\n"),
            ],
        );
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        assert_eq!(
            listed_ids(&section),
            vec!["habit-tracker/good"],
            "{section}"
        );
        assert!(!section.contains("nameless"), "{section}");
    }

    #[test]
    fn app_ui_section_carries_no_body_however_big_the_doc() {
        let tiny = doc("Reach metrics", "Where the numbers come from.", "x");
        let huge = doc(
            "Reach metrics",
            "Where the numbers come from.",
            &format!("{}\n{}", BODY_MARKER, "filler ".repeat(20_000)),
        );
        assert!(
            huge.len() > 100_000,
            "the fixture must be big or it proves nothing"
        );

        let small_ws = app_workspace("habit-tracker", &[("reach-metrics.md", &tiny)]);
        let huge_ws = app_workspace("habit-tracker", &[("reach-metrics.md", &huge)]);
        let small = render(small_ws.path(), "habit-tracker", "Habit Tracker");
        let big = render(huge_ws.path(), "habit-tracker", "Habit Tracker");

        assert!(!big.contains(BODY_MARKER), "a body reached the block");
        assert_eq!(
            small.chars().count(),
            big.chars().count(),
            "block size must follow the doc COUNT, never the doc SIZE"
        );
        assert!(big.chars().count() < 2_000, "{} chars", big.chars().count());
    }

    #[test]
    fn a_derived_description_is_bounded_by_the_render_ceiling() {
        let body = format!(
            "Opening line. {} {}",
            "padding ".repeat(20_000),
            BODY_MARKER
        );
        let ws = app_workspace(
            "demo-director",
            &[("flow.md", &format!("---\nname: Flow\n---\n{}\n", body))],
        );
        let section = render(ws.path(), "demo-director", "Demo Director");

        assert!(
            section.contains("- **Flow** (id: `demo-director/flow`)"),
            "{section}"
        );
        assert!(
            !section.contains(BODY_MARKER),
            "the body's tail reached the block"
        );
        assert!(
            section.chars().count() < 2_000,
            "{} chars",
            section.chars().count()
        );
    }

    #[test]
    fn every_id_the_block_lists_resolves_the_way_load_knowhow_resolves_it() {
        let ws = two_doc_workspace();
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        let ids = listed_ids(&section);
        assert_eq!(ids.len(), 2, "{section}");

        let dirs = fixture_dirs(ws.path());
        for id in &ids {
            let loaded = KnowhowStore::load_with_fallback(&dirs, id);
            assert!(
                loaded.is_some(),
                "the block lists '{id}', which does not load"
            );
            assert_eq!(loaded.expect("checked above").content.trim(), "Body.");
        }
    }

    #[test]
    fn a_reference_folder_takes_no_row_but_still_loads_by_id() {
        let reach = doc("Reach metrics", "Where the numbers come from.", "Body.");
        let table = doc("Field table", "Column by column.", "Body.");
        let ws = app_workspace(
            "habit-tracker",
            &[
                ("reach-metrics.md", &reach),
                ("reach-metrics/field-table.md", &table),
            ],
        );
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        assert_eq!(
            listed_ids(&section),
            vec!["habit-tracker/reach-metrics"],
            "a reference must not take a row of its own:\n{section}"
        );
        let loaded = KnowhowStore::load_with_fallback(
            &fixture_dirs(ws.path()),
            "habit-tracker/reach-metrics/field-table",
        );
        assert_eq!(
            loaded.map(|kh| kh.name),
            Some("Field table".to_string()),
            "the doc must still be able to load its own reference"
        );
    }

    #[test]
    fn every_id_the_block_lists_also_appears_in_the_routing_list() {
        let ws = two_doc_workspace();
        let section = render(ws.path(), "habit-tracker", "Habit Tracker");

        let app_summaries = KnowhowStore::load_app_summaries(
            &fixture_dirs(ws.path()).access,
            &ws.path().join("data/apps"),
        );
        let routing = build_knowhow_section(&[], &app_summaries);

        let ids = listed_ids(&section);
        assert_eq!(ids.len(), 2, "{section}");
        for id in &ids {
            assert!(
                routing.contains(&format!("(id: `{}`", id)),
                "'{id}' is in the app block but not the routing list:\n{routing}"
            );
        }
    }

    #[test]
    fn a_traversal_app_id_lists_no_knowhow() {
        let doc_text = doc("Secret", "Not an app's.", "Body.");
        let ws = two_doc_workspace();
        let outside = ws.path().join("data/secret/knowhow");
        std::fs::create_dir_all(&outside).expect("mkdir");
        std::fs::write(outside.join("leak.md"), doc_text).expect("write");

        assert!(app_knowhow_summaries_in(ws.path(), "../secret").is_empty());
        assert_eq!(
            app_knowhow_summaries_in(ws.path(), "habit-tracker").len(),
            2
        );
    }

    #[test]
    fn a_child_thread_context_carries_the_read_rule_by_wake_duty() {
        for duty in [
            WakeDuty::Declared(WakeMode::Wake),
            WakeDuty::Declared(WakeMode::WakeWhenAllDone),
            WakeDuty::Declared(WakeMode::NoWake),
            WakeDuty::Decide,
        ] {
            let context = child_thread_context(1, duty);
            assert!(context.contains("SUB-THREAD READ DECISION"), "{duty:?}");
            assert!(context.contains(duty.read_rule()), "{duty:?}: {context}");
            assert!(
                context.ends_with(&format!("{}\n[END THREAD CONTEXT]", duty.read_rule())),
                "{duty:?}: {context}"
            );
        }
        let context = child_thread_context(1, WakeDuty::NoParent);
        assert!(!context.contains("SUB-THREAD READ DECISION"), "{context}");
        assert!(context.contains("You are a child thread at depth 1"));
    }
}
