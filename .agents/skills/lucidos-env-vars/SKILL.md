---
name: lucidos-env-vars
description: 'Reference for every Lucidos environment variable: LUCIDOS_WORKSPACE, DATABASE_URL, LUCIDOS_MODEL, provider keys (Vertex/OpenAI/OpenRouter/xAI/local), embedding + extraction models, LUCIDOS_CODEX_PROTOCOL, and the network-bind resolution order. Use when configuring or launching the engine/gateway, or debugging startup, binding or provider/credential resolution. Use it too when changing a default, or touching net_config.rs, the llm/ provider modules, desktop.rs, install.sh, or scripts/lib/.'
---

# Lucidos Environment Variables

See `AGENTS.md` for the always-loaded rule on keeping database credentials out of command arguments.

**Which stored variables reach the engine.** Rows in Settings → System →
Environment Variables load by who saved them (ADR 0949). The engine process and
the thread terminal get only what the owner saved, plus the names in
`AGENT_LUCIDOS_NAMES` and `AGENT_ENGINE_NAMES`. An agent's other values stay in
agent commands, and one under a name that is the user's is held. The rules live
in `crates/lucidos-store/src/core/environment_variables/loading.rs`. When the
engine starts reading a new variable, add it to `ENGINE_READ_NAMES` in
`crates/lucidos-engine-boot/src/stored_variables/notices.rs`, or its test fails.

**Where a shipped install gets these from.** A service that launchd or systemd
starts inherits the service manager's environment, not the user's.
`~/.zprofile` and `~/.zshrc` never ran, so anything exported there is absent and
`PATH` is a bare system one. So the **gateway** hydrates a login shell first
thing in `boot()`, in `crates/lucidos-shell-env` (ADR 0326). It
is the root of the gateway → engine → coding-agent chain in both the `.app` and
the headless install.

- **When:** only with `LUCIDOS_PACKAGED=1` set and `SHLVL` absent. Both shipped
  installs set the first. A shell sets the second, so a terminal run is skipped,
  and the dev gateway never sets `LUCIDOS_PACKAGED`.
- **How:** `$SHELL -ilc` with a hard 5s bound. The fallback shell is `/bin/zsh`
  on macOS and `/bin/sh` on Linux.
- **What:** an **allowlist**, not the shell's whole environment: `PATH`,
  `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `LUCIDOS_OPENROUTER_API_KEY`,
  `LUCIDOS_XAI_API_KEY`, `LUCIDOS_LOCAL_BASE_URL`, `LUCIDOS_LOCAL_API_KEY`,
  `VERTEX_PROJECT_ID`, `VERTEX_REGION`, `GOOGLE_APPLICATION_CREDENTIALS`,
  `CLOUDSDK_CONFIG`, `CODEX_HOME`, `CLAUDE_CONFIG_DIR`.
- **Guarded folders:** `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `ZDOTDIR`,
  `TMUX_TMPDIR` and `SCREENDIR` are passed on as `LUCIDOS_LOGIN_SHELL_<name>`.
  Only the agent sandbox reads those, to guard the owner's start-up files there.
  A child shell that got `ZDOTDIR` itself would skip `~/.zshenv`.
- **Never override:** a variable **already set in the process always wins**. So
  the provider variables `install.sh` bakes into the plist or unit outrank the
  profile. `PATH` is the exception: it is merged shell-first over the inherited
  one, since the service manager always sets one.
- **Excluded on purpose:** everything off the list (`LUCIDOS_MODEL`,
  `LUCIDOS_BIND_*`, `LUCIDOS_TLS_*`, `DATABASE_URL`, the proxy variables, …). A
  shell profile can never repoint a shipped install's model, topology or
  storage.

Add a variable to that allowlist only when its absence makes a provider or a
tool unreachable.

- `LUCIDOS_WORKSPACE` — workspace dir (default `./workspace`)
- `LUCIDOS_RESTORE_GENERATION`: the launcher captures the durable restore
  generation for each coding-agent run. The value is a restore UUID or
  `none`. The CLI sends it to the session's own engine. Stored environment
  variables cannot set it.
- `LUCIDOS_GATEWAY_DATA`: the gateway's private data folder: registry, embedded
  Postgres and logs. `install.sh` writes it into the service unit, by default
  `<prefix>/<name>`. A re-run without it keeps the unit's value. `uninstall.sh`
  needs it to purge a folder outside the prefix (ADR 0959).
- `LUCIDOS_DESKTOP_GATEWAY_DATA`: the packaged macOS desktop service passes its
  app-data directory to its gateway. The gateway
  serves client lifecycle records only if the value matches its
  resolved private data directory. Unset for headless, disposable and source
  gateways.
- `TMPDIR`, `TEMP`, `TMP` and `CLAUDE_CODE_TMPDIR` name the coding-agent thread's private scratch. `TMPPREFIX` points at its `zsh` prefix. The engine sets these after workspace variables. Use `$TMPDIR`, never a shared temporary tree.
- `LUCIDOS_AGENT_SANDBOXED`: Lucidos sets `1` on sandboxed children, including coding agents under minimum protection. A nested engine whose native probe cannot nest uses its existing inherited-sandbox mode when this marker is present. Disposable package launchers preserve a supplied `1` through environment clearing; they never invent it or pass through other values. See `system-knowhow/agent-sandbox.md`.
- `LUCIDOS_READ_ONLY_WORKSPACES`: Lucidos sets it on sandboxed children. It lists
  the workspaces the sandbox closes to that process, joined like `PATH`. Only the
  text beside a refused write reads it, so changing it opens nothing.
- `LUCIDOS_CLI_CONNECT_WAIT_SECS`: override both CLI engine retry windows in
  whole seconds (`0` disables). Unset or invalid values use 30 seconds for
  refused or unreachable connections and 10 minutes for explicit boot rejections.
  See `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` for retry
  safety and response deadlines.
- `LUCIDOS_SYSTEM_KNOWHOW_DIR` / `LUCIDOS_SYSTEM_WIDGETS_DIR`: the shipped
  `system-knowhow/` and `system-widgets/` (the *built-in widgets*, ADR 0415).
  Both shipped launchers set them to the staged copies, and e2e points them at
  its own checkout. Set means authoritative: a missing dir warns and is never
  replaced by the repo copy. Unset falls back to `<repo>/<name>`. One resolver
  serves both, `core::shipped_dir::resolve_shipped_dir`.
- `DATABASE_URL` — Postgres connection string for the engine, set by the gateway. The engine caches it, then removes it from its own env at boot, so no subprocess inherits it (ADR 0481). A user variable named `DATABASE_URL` still reaches subprocesses: it is the user's own project setting.
  - A packaged gateway hands the engine a socket URL naming a private `passfile`. The host is the *cluster socket directory* (ADR 0452).
- `LUCIDOS_ENGINE_RESTART_SPAN`: per-launch restart timestamps from the gateway. The engine adds them to `EngineBootCompleted` when present.
- `LUCIDOS_RELOAD_RESTART_SPANS`: workspace-keyed restart timestamps carried across a gateway re-exec. The gateway forwards only the matching workspace's span.
- `LUCIDOS_GATEWAY_RELOAD_METADATA` carries drain PIDs, signal times and the observed gateway build ID and mtime across a gateway re-exec. The successor resumes scoped reaping and seeds the build check only if the ID and mtime match. The gateway removes this variable from engine launches.
- `LUCIDOS_MANAGED_DATABASE`: gateway-only provenance for a database provisioned by the bundled password-only backend. The gateway sets `1` only for embedded provisioning and removes inherited values otherwise. The engine pins it with `DATABASE_URL` before user overlays and scrubs it before children spawn. Stored user variables cannot set it. An unmarked Unix database refuses sandboxed spawns; TCP databases and explicit owner sandbox opt-out retain their behavior (ADR 0720).
  - No program loads a `.env` file (ADR 0969), so only the launcher can grant provenance.
- `LUCIDOS_DATABASE_CONTAINER`: the Docker container that runs the engine's own database, on a source install. The gateway sets it for each engine and restore, and removes an inherited value. Without a gateway, `setup_postgres` exports it. The engine captures it with `DATABASE_URL`, scrubs it, and runs `pg_dump`, `pg_restore` and `psql` in that container when `PATH` offers only replaceable ones. Stored user variables cannot set it.
- `LUCIDOS_WORKSPACE_ORIGIN`: the gateway's registered origin, passed to each
  spawned engine. `agent`, `demo`, `eval` and `e2e` are machine-made and keep
  agent-role table writes. Every other value, including missing or unreadable,
  gives the agent role no table write (ADR 0760). Read at boot and reserved
  against stored environment rows.
- `LUCIDOS_E2E_ISOLATE_ORIGIN`: set to `1` by `scripts/lib/e2e.sh` so script-run
  e2e engines stay isolated from `origin`, `follow_main`, and the lander lock.
  `LUCIDOS_WORKSPACE_ORIGIN` stays unchanged so e2e tests keep exercising the
  read-only human agent database role.
- `LUCIDOS_DATABASE_URL` — the engine's handle on the workspace database for agent surfaces: CC and Codex sessions, chat `run_bash` / `run_python`, scheduled scripts, triggers and background tasks. Nothing else gets it. It carries `options=-c default_transaction_read_only=on`, so DDL and DML fail unless a transaction says `BEGIN READ WRITE`. It signs in as the workspace's *agent role* (`<database>_agent`), never the engine's role: it cannot select a secret column or connect to another database (ADR 0509). That role writes no table, even inside `BEGIN READ WRITE`, unless the workspace is machine-made (ADR 0760). Built by `core::lucidos_database_url_env` from the URL `core::set_agent_database_url` records at boot, reserved, and masked in tool output.
  - **Never put the URL or password in argv.** Run `psql "$LUCIDOS_DATABASE_URL" -c '…'`: the persisted `Bash` tool-call payload then names the variable only.
  - The engine sets no `PG*` variables. So an empty or unset connection string, such as `psql "$UNSET_VAR"`, reaches no database.
- `LUCIDOS_SECRET_KEY_STORE`: which *key store* holds the workspace keys (the secrets key and the backup key), `keychain` or `file`. Unset, an engine inside the signed macOS `.app` uses the Keychain and every other build a key file under the private entry `secret-keys/`. The disposable packaged service explicitly sets and validates `file` so every key stays inside its owned private directory (ADR 0702). `keychain` off macOS, or any other value, fails the boot. Resolved once by `key_store::resolve` (ADR 0509).
- `LUCIDOS_EXTERNAL_PG_PORT`: dev scripts and e2e only. A native Postgres
  already listening on this loopback port (user `lucidos`, password from
  `shared_pg_password` in `scripts/lib/pg_secret.sh`) replaces the shared
  Docker cluster. E2E GitHub mode sets it on macOS runners,
  which have no Docker. Read by `shared_pg_psql` (`scripts/lib/workspace.sh`),
  `e2e/db-helpers.ts` and `api_support/mod.rs`. Unset means Docker.
- `LUCIDOS_BOOT_WITHOUT_PROVIDER` — obsolete and ignored (ADR 0613). Every
  launch mode boots without a provider. Health reports `llm_configured: false`,
  and chat points to Settings → Providers. Provider configuration
  takes effect live. Older launchers may still set this variable.
- `LUCIDOS_MODEL` — LLM model (default `claude-opus-5-6@default`). `[1m]` = 1M context. `gpt-*` = OpenAI.
- `VERTEX_PROJECT_ID` / `VERTEX_REGION` configure Vertex AI.
  Project resolution tries the environment, then ADC and gcloud config files,
  then the `gcloud config` subprocess. The engine checks
  `$GOOGLE_APPLICATION_CREDENTIALS`, then
  `${CLOUDSDK_CONFIG:-~/.config/gcloud}/application_default_credentials.json`.
  It uses ADC's `quota_project_id` or gcloud's `[core] project`.

  Packaged builds can refresh `authorized_user` ADC without a gcloud binary.
  Other ADC types use the dev-only subprocess fallback.
  See `crates/lucidos-llm/src/llm/vertex_adc.rs`.
  - Region resolution order: the `vertex_region` preference, then a
    non-empty `VERTEX_REGION`, then `europe-west1`. The default lives in the
    catalog spec `prefs::VERTEX_REGION`
    (`crates/lucidos-store/src/core/preference_catalog.rs`), and the frontend
    reads it from the generated
    `packages/lucidos-sdk/src/generated/preference-catalog.ts`. So the
    Settings dropdown beats the env var. An exported value counts only if the
    engine process inherited it. Startup logs which input won, and warns when
    the preference read failed. A preference change hot-swaps into a running
    engine via `spawn_vertex_region_subscriber`.
- `OPENAI_API_KEY` supplies the `openai` provider for `gpt-*` models.
  Resolution tries the stored credential, the environment key, then the Codex
  CLI's `apikey` login in `${CODEX_HOME:-~/.codex}/auth.json`.
  OAuth logins are ignored. The engine reads the detected key at provider-build
  time and never persists it. See `crates/lucidos-llm/src/llm/openai_cli_auth.rs`.
  Codex reviews are disabled (ADR 0858); OpenAI-model reviews run through Pi.
- `ANTHROPIC_API_KEY` supplies the direct `anthropic` provider when no stored
  credential exists. The engine sends it via `x-api-key` and ignores Claude Code logins.
  `resolve_anthropic_auth` serves the provider, Anthropic web search and the
  built-in app proxy. See `crates/lucidos-llm/src/llm/provider_credentials.rs`.
- `LUCIDOS_OPENROUTER_API_KEY` — fallback for the `openrouter` provider (e.g. GLM 5.2 `z-ai/glm-5.2`) when no `openrouter` credential is set
- `LUCIDOS_XAI_API_KEY`: fallback for the `xai` provider (the Grok family, e.g. `grok-4.6`) when no `xai` credential is set. xAI's API is OpenAI chat-completions compatible at `https://api.x.ai/v1`. The engine serves it with the same `OpenAiProvider` as OpenRouter and local, only the base URL differs. Ids are bare here; the same models via OpenRouter carry an `x-ai/` prefix and use the OpenRouter key instead
- `LUCIDOS_OPENCODE_FREE`: turns on the keyless `opencode-free` provider, OpenCode's free tier on the Zen relay at `https://opencode.ai/zen/v1`. Truthy values are `1`, `true`, `yes`, `on`. Below the `opencode_free_enabled` preference (Settings → Providers), which wins when set. There is no key and no credential: the relay serves the free models anonymously and rejects a bearer it does not recognise, so the engine sends no `Authorization` header. Off by default, because a request carries the user's prompt to a third party and several free models may train on it.
- `LUCIDOS_LOCAL_BASE_URL` / `LUCIDOS_LOCAL_API_KEY` — base URL + optional key for the `local` OpenAI-compatible provider (Ollama / LM Studio / vLLM / llama.cpp). Base URL defaults to Ollama `http://localhost:11434/v1`; also settable via the `local_base_url` preference (Settings → Providers). The local provider is built only when a base URL or key is configured.
- **The `claude-gateway` provider has no env var, on purpose** (ADR 0508). Its sign-in is a device code a person confirms, so an env-only setup could never finish. Its URL is the `claude_gateway_url` preference, set by `lucidos claude-gateway sign-in --url` or Settings → Providers. A Claude Code gateway login is never reused: Lucidos signs in as itself.
- **The `chatgpt-plan` provider has no env var either** (ADR 0636). Sign in with ChatGPT needs a person in a browser, so set it up with `lucidos chatgpt-plan sign-in` or Settings → Providers. `OPENAI_API_KEY` never feeds it, and the Codex CLI's `chatgpt` login is never read.
- `CLAUDE_CODE_ENABLE_TELEMETRY=0` or `DISABLE_TELEMETRY=1` in the engine's own environment turns off *gateway usage telemetry*. It wins over the gateway's managed settings, as it does for Claude Code (ADR 0510). Read by `llm/claude_gateway/telemetry/switch.rs`. An engine launched from a shell that exports either sends nothing, and Settings no longer shows the telemetry line.
- `TYPESAFE_API_KEY`: fallback for the `jev` System One row when no `typesafe` credential is set, with no third level below it. Clef and the custom endpoint have none. **Not a chat provider, and never in the chat model picker:** Jev answers typed Choice / Noul / Score questions, so it has no `ProviderKind`. **A key on its own switches nothing.** Each judgment site owns a preference (`judgment_command_guard`, `judgment_query_classification`, `judgment_memory_find`) reading `chat` or a System One row id, and `chat` is the unset default. Picking `jev` with no key logs once and runs that site on its chat model (`llm::judgment::select::system_one_for`, ADR 0363).
- `LUCIDOS_EMBEDDING_MODEL` — embedding model (`bge-small-en-v1.5` or `multilingual-e5-small`, default `multilingual-e5-small`)
- `HF_HOME` / `FASTEMBED_CACHE_DIR` / `HF_ENDPOINT`: where the ~465 MB embedding model is cached, and which hub it comes from. **Neither cache variable is Lucidos's.** Both are read by `fastembed` itself, so the engine mirrors its resolution order exactly (`HF_HOME`, then `FASTEMBED_CACHE_DIR`, then a default) in `memory::model_download::cache_dir`. The engine pre-fetches the files into `hf-hub`'s cache layout itself, for byte progress and read deadlines, and `fastembed` then loads them. So drift between the two downloads the model twice.
  - **The cache is per user or per install, never per workspace** (ADR 0061). A spawned engine INHERITS it. The packaged app sets `<app-data>/fastembed`, and the headless service `<data>/fastembed`.
  - With neither set, the engine defaults to `${XDG_CACHE_HOME:-$HOME/.cache}/lucidos/fastembed`, the path `scripts/e2e-embedder.sh` also seeds. With no per-user cache root at all, it falls back to `<workspace>/.lucidos/fastembed`.
  - The engine applies that default by SETTING `FASTEMBED_CACHE_DIR` early in `main`, before `apply_to_process_env`. So both halves agree, and a value the user stored in Settings still wins.
- `LUCIDOS_EXTRACTION_MODEL`: the first model every unset background task tries, except the command judge. It goes ahead of a purpose's measured lead too. It runs if a configured provider serves it; otherwise the *auxiliary default* applies (`engine/aux_purpose/default.rs`). Unset by default.
- `LUCIDOS_EVAL_JUDGE_PROVIDER`: which provider serves the ADR 0087 context-mode eval's judge, one of `vertex`, `anthropic`, `openai`, `openrouter`, `xai` or `local`. The judge calls its model through the engine's provider layer, so it reaches every provider the engine reaches. Unset, the engine's routing decides from the judge model id, so a `claude-` id goes to Vertex. When that provider is not configured here, and exactly one other is, the judge uses that one and prints which. One call proves the pair before the first probe, so a bad credential or a missing model fails the command, not the results file. The other `LUCIDOS_EVAL_*` variables live in `scripts/eval-context-mode.sh`'s header, and the judge itself in `crates/lucidos-engine-bin/src/bin/lucidos-eval/judge.rs`.
- **Frontend preview** (dev only, `engine::frontend_preview`, ADRs 0055 and 0267).
  - `LUCIDOS_FRONTEND_PREVIEW_KEY` is set BY the gateway ON an engine it spawns. It is the shared `lucidos-gateway-stamp::frontend_preview::key` of that gateway's identity, a routing key rather than a credential. The gateway clears any inherited value before handing over its own.
  - `LUCIDOS_FRONTEND_PREVIEW_SOCKET` and `LUCIDOS_FRONTEND_PREVIEW_WORKSPACE_ID` are set by the engine on its Node preview launcher. They name the private `.lucidos/frontend-preview/vite.sock` and the workspace slug. The launcher serves HTTP and HMR on this Unix socket only; the authenticated gateway proxies it under `/~preview/<key>/<slug>/`. There is no preview TCP port, certificate handoff, API proxy or Vite cookie gate.

  - With no gateway (`LUCIDOS_GATEWAY_PORT` unset), or no valid gateway preview key, the engine refuses to start a preview.
- **Dev window** (dev only, `crates/lucidos-app/src/dev_window.rs`, ADRs 0461 and 0659). `run_dev_window` in `scripts/lib/workspace.sh` sets all three on every start. Never set them by hand.
  - `LUCIDOS_DEV_WINDOW_URL`: the page the window opens on.
  - `LUCIDOS_DEV_WINDOW_RELAUNCH_FILE`: where the window writes `main`'s page before it exits to follow a switch.
  - `LUCIDOS_DEV_WINDOW_RECORDS_DIR`: where the window keeps its session record and the window-state plugin's file. The checkout's `.launch/dev-window/`, or `.launch/dev-window-no-gateway/` under `LUCIDOS_NO_GATEWAY`. Unset, a dev window records nothing and runs no window-state plugin, so it never touches the packaged app's records.
- `LUCIDOS_FORCE_QUERY_CLASSIFICATION`: pins what a chat turn's query classifier answers, instead of asking the LLM. `all` uses `QueryClassification::default()`, so all three needs are true with no sub-queries, and the Flash call never happens. `none` sets all three false, and any other value, including unset, classifies exactly as it always did. Read once per process, trimmed and case-insensitive, and a typo pins nothing rather than failing the boot. **Set by the context-mode eval harness, where a classifier disagreement voids a task pair** (`crates/lucidos-engine-bin/src/bin/lucidos-eval/workspace.rs` § `arm_engine_env`), and by the e2e harness (`scripts/lib/e2e.sh`). Both eval arms pin `all` so the curated context mode still has a memory section to drop (see `engine/chat/process_helpers.rs` § `forced_classification`, and ADR 0087).
- `LUCIDOS_EVAL_FULL_CAPTURE`: makes the engine persist WHOLE `ContextCaptured` section bodies, instead of truncating each head and tail at 8,000 chars. Off unless set to `1`/`true`/`yes`/`on`, read once per process, and a typo lifts nothing rather than failing the boot. **Set by the context-handling benchmark on every arm it boots** (`crates/lucidos-engine-bin/src/bin/lucidos-eval/workspace.rs` § `arm_engine_env`), and by nothing else: it is engine-read like `LUCIDOS_FORCE_QUERY_CLASSIFICATION`, and permanent harness infrastructure rather than a diagnostic, so it carries no `docs/temporary-measures.md` row. A section's two sizes stay the true assembled lengths either way, so no size figure moves. What changes is disk, since a body-bearing capture runs near 130 kB. Three consumer paths would ship hundreds of megabytes if a normal workspace did this (`crates/lucidos-engine/src/engine/eval_capture.rs`, ADR 0110).
- `LUCIDOS_PIN_ENGINE_VERSION`: pins a dev engine to the build it runs (`VersionTracking` in `crates/lucidos-engine-boot/src/engine/engine_version.rs`). Only `1` pins, read once at boot. A pinned engine never reports `source_behind_head` or `update_available`, and never advances its served client to a newer `dist/`. So self-heal never rebuilds it, and neither a version toast nor a Refresh toast appears. An explicit Apply or *Rebuild* still builds. **Set by the e2e harness only** (`scripts/lib/e2e.sh`): a commit landing in the checkout mid-run used to rebuild the e2e engine and toast over unrelated specs.
- `LUCIDOS_LAUNCH_TREE`: `off` makes a primary checkout build its engine live instead of in a launch tree (`launch_tree_wanted` in `scripts/lib/launch_tree.sh`, ADR 0668). Only `off` counts. **Set by `scripts/e2e-github-shard.sh` only** (ADR 0693): a runner's checkout never moves, and its restored build state lives in `target/`.
- `LUCIDOS_TEST_DATABASE_URL`: an external Postgres with pgvector for `scripts/test-engine.sh`, instead of its Docker container. It becomes the tests' `TEST_DATABASE_URL`, and the leaked-database sweep runs there. **Set by `scripts/e2e-github-shard.sh` on a macOS runner**, which has no Docker and starts a native Postgres.
- `LUCIDOS_E2E_LOCAL`: keeps an e2e script on this host instead of handing off to GitHub mode (`e2e_github_handoff` in `scripts/lib/e2e_github.sh`, ADR 0386). Only `1` counts. The hand-off exports it whenever it decides to run locally. The driver's local leg and the GitHub runner shard set it too, so a nested e2e script never pushes a second run. Pass `--local` rather than setting it by hand.
- `LUCIDOS_CODEX_PROTOCOL` — which protocol drives Codex sessions: `app-server` (default — persistent JSON-RPC child; permission cards, streaming, graceful interrupt) or `exec` (per-turn `codex exec` escape hatch, sandbox-only guard). See ADR 0005.
- `LUCIDOS_PRIVATE_DIR`: moves the private subtree off `~/.lucidos/private` (`lucidos_home::private::relocated`, and `lucidos_private_entry` for the shell). Every private entry then resolves inside it, and no older home path is considered. Everything else in `~/.lucidos` stays put, so the port registry, build slots and engine cache remain machine-wide. The local e2e harness sets it to the e2e root's `private/`. An engine started under it hides it from its own agents too.
- **Build slot** (`lucidos build-slot`, ADR 0070, ADR 0210 and ADR 0304). The pool is host state under `$HOME`, shared by every workspace on the machine, so none of these is a per-workspace setting.
  - `LUCIDOS_MAX_CONCURRENT_BUILDS`: the slot count for this process, above the capacity file beside the pool and above the host-RAM derivation. Zero and junk are ignored rather than honoured, because a count of 0 would freeze every build on the host.
  - `LUCIDOS_BUILD_SLOT_DIR`: moves the pool off `$HOME/.lucidos/build-slots`. The test seam, and what keeps a suite off the real machine-wide pool.
  - `LUCIDOS_BUILD_SLOT_HELD`: the slot index. The broker exports it to a wrapped build, and a launch build exports it to the steps its lease covers. A nested wrapper reuses the slot and core share.
  - `LUCIDOS_BUILD_SLOT_WAIT_SOCKET`: the task-local socket the background watchdog passes to its subprocess. A waiting broker holds a connection here until it leaves the slot queue.
  - `LUCIDOS_BUILD_SLOT_LEASE_NICE`: the lease's nice increment, exported by the build shell for each wrapped step. The step's broker applies it and removes it from the command's environment.
  - `LUCIDOS_BUILD_SLOT_LEASE_OWNER`: the build shell's PID, passed to the lease helper. The helper checks it before asking for a slot so it cannot acquire after reparenting.
  - `LUCIDOS_BUILD_SLOT_LEASE_RECORDS`: set by the build shell on its lease helper. The helper then prints a six-field `granted` line, adding the request id and the granted class.
  - `LUCIDOS_BUILD_SLOT_REQUEST_ID`: the hold's request id, exported to every command under a slot. A nested step puts it on its `BuildSlotStepCompleted` record.
  - `LUCIDOS_BUILD_SLOT_GRANTED_CLASS`: the class the enclosing hold was granted, exported beside the request id. A nested step reports it as `class`, or `null` when it is unset or unknown.
  - `LUCIDOS_BUILD_SLOT_NICE`: the nice increment a granted build runs at (default 10). `0` opts out, which is what a foreground build you are waiting on wants. A non-root process cannot lower the increment again, so this is chosen before the build starts.
  - `LUCIDOS_BUILD_SLOT_CLASS`: `ordinary` by default, `priority` for the engine's Apply rebuild, or `background` for automatic main repairs. Priority waiters win freed slots; background waiters yield to all chosen work. Nice defaults are 10, 0 and 15 respectively. Unknown values remain ordinary.

    Older engines' `LUCIDOS_BUILD_SLOT_PRIORITY=1` remains a compatibility alias only when the class is unset. The broker strips both inputs from the build tree it admits. The repair's durable start event controls every resume, successor and child spawn. Historical manual repair starts still resolve to `ordinary`.
  - `RUSTC_WRAPPER`: the engine sets it for coding-agent sessions and their background tasks, after every override. Sandboxed agents get the wrapper of the *compile server*, which sets the real `SCCACHE_SERVER_PORT`. The wrapper runs the compiler itself for private scratch, for C code and when no server answers. All other agents get an empty value, which overrides Cargo configuration (ADR 0982). The cache is `sccache-agents-sandboxed` under `${XDG_CACHE_HOME:-$HOME/.cache}/lucidos/`. The server reads its 25 GiB cap at startup (ADR 0884) and runs below the engine's priority.

    The daily sweep removes an agent cache only after 14 days without writes and a refused loopback connection. The default daemon on 4226 still serves Apply.
  - `OPENSSL_NO_VENDOR`, `OPENSSL_DIR`, `OPENSSL_STATIC`: not Lucidos's either. The same env adds them in a Lucidos source tree whose *compile mode* links the shared prebuilt OpenSSL under `${XDG_CACHE_HOME:-$HOME/.cache}/lucidos/openssl/` (`runtime::compile_mode`, ADR 0392). The mode is pinned in `target/.lucidos-compile-mode`, so every build in a worktree agrees. External-repo and app worktrees, Apply and release builds never get them.
  - `CARGO_BUILD_JOBS`: not Lucidos's, but the broker sets it on a granted build. The share is the host's cores divided by the slots held, never below the fixed `cores / capacity` share and never below 1. A value the caller already set always wins, which is how `scripts/lib/e2e.sh` keeps its release cap.
- **Build memory gate** (`scripts/build-memory-gate.sh`, ADR 0351). Run before every build through `with-build-slot.sh` and before every `/harden` cargo suite.
  - `LUCIDOS_BUILD_MEMORY_WAIT_SECS`: how long a NO-GO host is waited for before the build is refused with exit 72 (default 900).
  - `LUCIDOS_BUILD_MEMORY_POLL_SECS`: seconds between readings while waiting (default 30).
  - `LUCIDOS_E2E_WARN_SAMPLES` and `LUCIDOS_E2E_WARN_SECS`: tune macOS warn confirmation. See `scripts/lib/host_memory_guard.sh` for defaults and scope.
  - `LUCIDOS_BUILD_MEMORY_GATE_PASSED_AT`: exported BY a caller that just passed the gate, as epoch seconds. A nested gate within 60 s of it skips its readings. Never set it by hand.
- `LUCIDOS_ORT_MIRROR_URL`: build-time only, read by the vendored `ort-sys` build script (`crates/vendor/ort-sys/build.rs`, ADR 0595). It replaces the base URL the ONNX Runtime archive is fetched from before `parcel.pyke.io`. The path after the base is the upstream path after `msort-binary/`. A download must still match the `dist.txt` SHA-256, so a wrong mirror falls through to upstream.
  - Unset in normal use. `ORT_LIB_LOCATION` skips the download entirely.
- `LUCIDOS_CC_ADDITIONAL_DIRECTORIES`: set BY the engine on every Claude Code session, and read by `lucidos cc-agent-guard`. It holds the session's `--add-dir` list as a JSON array of strings. Claude Code loads agent definitions from those directories, and the hook payload does not name them. With no grants the engine removes it, so an inherited value cannot leak in. Never set it by hand. See `crates/lucidos-agent-claude-code/src/claude_code.rs` and `crates/lucidos-cli/src/cc_agent_definitions.rs`.
- `LUCIDOS_CACHE_PROBE`: **temporary diagnostic**, off unless set to `1`/`true`/`yes`/`on`. Logs one `[CacheProbe] req` line per Claude request and one `[CacheProbe] resp` line per response, on both the Vertex and direct-Anthropic paths. The request line hashes each prompt-cache prefix segment (tools, system, messages) on its serialized JSON bytes, and censuses every `cache_control` marker. Joined on `thread`/`turn`/`round`, the pair says whether a zero-read call sent different bytes than the call before it. Read once at first use, so it cannot be flipped under a running engine. Registered in `docs/temporary-measures.md`; see `crates/lucidos-llm/src/llm/cache_probe.rs`.
- **Git clone credentials read NO environment variable.** One helper (`crates/lucidos-content/src/core/git_auth.rs`) authenticates every engine clone: the marketplace scan, the plugin install fetch, and both `git_clone` routes. An HTTPS secret comes from the **credential store** alone, matched on the credential's own Base URL. `GITHUB_TOKEN`, `GH_TOKEN`, `GIT_TOKEN` and the `GH_HOST` allowlist are gone: the environment store shows its values in plain text in Settings. An SSH URL still presents an ssh-agent key, and `git credential` is still consulted, since neither carries a secret through Lucidos. Setup: `system-knowhow/plugins/authoring-a-marketplace.md` § Private and internal repos.
- **Network bind.** Every engine binds loopback, whatever the environment or `network.toml` says (ADR 0826). Only the gateway's bind is configurable. It defaults to loopback-only, and a malformed value fails safe to loopback, never to all.
  - `LUCIDOS_BIND_LOOPBACK` (engine only) no longer moves the bind. The gateway sets it as the *behind-gateway* signal, which picks the API base URL handed to subprocesses and skips the `lucidos.toml` port pin. `LUCIDOS_BIND_ADDR` and `LUCIDOS_BIND_ALL` are read by nothing, and stay reserved names in the environment store.
  - Gateway resolution precedence, highest first: `LUCIDOS_GATEWAY_BIND_ADDR` (a literal IP, e.g. a Tailscale `100.x` address) → `LUCIDOS_GATEWAY_BIND_ALL` (`1` = all interfaces, `[::]` dual-stack) → the machine-global `network.toml` → loopback. The resolver lives in `crates/lucidos-gateway/src/net_config.rs`.
  - `network.toml` is a *private entry*: `~/.lucidos/private/network.toml`, or `~/.lucidos/network.toml` in a home an older release created. It holds `[gateway] bind = "loopback" | "all" | "<IP>"` and an optional `[external_address]` table of `<port> = "<origin>"`. The gateway reads it at boot; the engine never does. An older file's `[engine] inherit` line is ignored, and the next save drops it. Env vars override the file, so launch scripts and e2e are unaffected.
  - **A specific `<IP>` bind ALSO binds `127.0.0.1`** (loopback retention, `net_config::bind_socket_addrs`). Co-located callers reach these processes over loopback: the dev scripts POST the gateway control API over `localhost`, and the engine's Apply-restart callback hits `127.0.0.1:<gateway_port>`. Binding ONLY the tailnet IP wedged those callers. Binding the IP **and** loopback fixes it without widening exposure, since loopback is host-only. A wildcard (`0.0.0.0`, `::`) binds alone: it already accepts loopback, and Linux refuses a second socket on its port. The gateway reaches its engines over their engine sockets, never TCP (ADR 0445).
  - It is edited from the picker (machine-global, `/~/api/v1/control/network-config`). A change takes effect only after a gateway **restart**, because a live socket cannot be re-bound.
  - An engine that stays unreachable past `BOOT_ESCAPE_BUDGET` (gateway `server.rs`) gets a manual "Back to workspaces" link on the boot splash, instead of a refresh forever.
- `LUCIDOS_EXTERNAL_ADDRESS` (gateway only). This gateway's *external address*: the origin other devices reach it at through a route the user runs (ADR 0550). A valid origin wins over the `[external_address]` entry for this gateway's port in `network.toml`, and locks every writer: the control `PUT /~/api/v1/control/external-address` answers 409. Empty is unset, and an invalid value is logged and ignored, as an invalid bind address is. Resolved per request in `net_config::resolve_external_address`, so the file half needs no restart. `install.sh --external-address` writes the file, never this variable.
- **Engine credentials are files, not variables.** The private entries `local-token` (full authority) and `hook-socket-token` (webhook delivery only) are minted 0600 at boot. The gateway or an engine, whichever starts first, mints them. The dependency-free `lucidos-local-token` crate owns both. The engine binds loopback only, so it checks neither: the local token only attributes a caller as a local process (`api::local_auth`). The CLI, the gateway proxy hop and the hook socket already send the right one; nothing else should.
- `LUCIDOS_HOOK_PORT` (set by the gateway, read by the gateway and the engine). The port the *hook socket* binds, the listener that answers webhook deliveries and nothing else (ADR 0097). Unset, it is the gateway's own port plus ten, so 5261 in dev and 5262 packaged, which keeps the two coexisting as their gateways do. The gateway resolves it once and passes it to every engine it spawns, so `scheduler/webhook_ingress` never re-derives the port it probes. `0` switches the socket off, so the probe has nothing to probe, and an unparseable value does the same with a log line: a listener on a port nobody meant to open is worse than none. Bound to `127.0.0.1` unless `LUCIDOS_HOOK_BIND_ADDR` says otherwise: `tailscale funnel` proxies from this machine, so loopback is what it reaches.
- `LUCIDOS_HOOK_BIND_ADDR` and `LUCIDOS_PUBLIC_BIND_ADDR` (read by the gateway). The IP the hook socket and the public listener bind, for a container whose Service reaches the pod IP (ADR 0624). Unset or empty, `127.0.0.1`. An IP literal only (`0.0.0.0`, `::`, a pod IP); anything else logs and stays on loopback, never widening the bind. `system-knowhow/remote-access/settings-access-3.md` § In a container lists the pod env vars.
- `LUCIDOS_PUBLIC_PORT` (read by the gateway). The port of the *public listener*: a listener (loopback by default) that serves the whole gateway. Every request on it counts as public, so a typed pairing code is refused there (ADR 0615). A tunnel or reverse proxy points at it, and `LUCIDOS_PUBLIC_BIND_ADDR` moves it off loopback. Unset, it is the gateway's own port plus thirty: 5281 in dev, 5282 packaged. `0` switches it off, and an unparseable value does the same with a log line.
- `LUCIDOS_TAILSCALE_BIN` (absolute path to the Tailscale CLI) overrides the
  built-in candidate probe in `lucidos_tailscale::resolve_tailscale_binary`.
  That probe has one copy, shared by the engine, the gateway and the desktop app.
  - **Unset (the norm):** it probes `/usr/local/bin/tailscale`,
    `/opt/homebrew/bin/tailscale` and `/usr/bin/tailscale`, then falls back to
    bare `tailscale` on `PATH`.
  - **The macOS `Tailscale.app` GUI executable is excluded.** It is not a CLI:
    headless, it exits **0** while printing `Tailscale.CLIError error 3`. The
    probe stops at the first EXISTING candidate, so the app would shadow the
    working CLI on every Mac that has it.
  - **Why absolute paths.** A **packaged app's `PATH` holds none of the places a
    CLI is actually installed**. Finder and launchd give it the bare
    `/usr/bin:/bin:/usr/sbin:/sbin`, so a bare-name spawn silently failed there.
    Login-shell hydration does not change that: it is best-effort, only the
    gateway does it, and the `.app` CLIENT role runs the Access buttons.
  - **Scope: actions only.** The Network access "Detected Tailscale" hint and the
    Mobile Access tailnet state come from the machine's interface list, with no
    CLI. So this variable affects only **Settings → Access**'s Sign in and
    Expose buttons (`tailscale up` / `tailscale serve`). Neither detection nor
    this override can change what a process binds to.
- `LUCIDOS_ENFORCE_OWNER_APPROVAL` (engine only, temporary rollback toggle; see
  `docs/temporary-measures.md`). Controls whether permission-card routes enforce
  gateway-stamped approval claims (ADR 0883). Unset or any value other than
  `0`, `false`, or `off` enforces (`OwnerApprovalMode::Enforcing`). Setting `0`,
  `false`, or `off` enables `DualSupport` telemetry mode during rollout.
