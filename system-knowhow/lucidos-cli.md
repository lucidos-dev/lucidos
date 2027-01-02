---
name: Lucidos CLI (`lucidos`)
description: Use `lucidos` from Python, Bash or coding agents. Write workspace data, emit, query or await events, apply changes, call APIs, spawn threads across workspaces or request OAuth history repair.
---

<!-- domain-event: BuildSlotAcquired: The CLI emits this domain event when a contended host build acquires a slot. -->
<!-- domain-event: BuildSlotWaiting: The CLI emits this domain event when a host build must wait for a slot. -->
<!-- domain-event: ComfortStateImported: Example domain event emitted by a comfort-data import. -->

<!-- domain-event: OuraSleepImported: Example domain event emitted by a wearable sleep-data import. -->

<!-- domain-event: BuildSlotReleased: The CLI emits this domain event when a host build slot is released. -->
<!-- domain-event: BuildSlotStepCompleted: The CLI emits this domain event after a wrapped command exits under an inherited slot. -->
<!-- domain-event: AnalysisCompleted: Example domain event emitted by an analysis script. -->
<!-- domain-event: DataImported: Example domain event emitted by a data-import script. -->

# `lucidos` CLI

A shell command on the `PATH` of every subprocess Lucidos spawns: Python scripts, bash scripts, and coding-agent sessions (Claude Code, Codex, Pi or Copilot). Use it when a script needs to:

- write files into the workspace's `data/` directory
- page through an event sequence or seal a local trigger's projection checkpoint
- emit a domain event, or query the event store (`events query` returns engine thread and system events as well as domain events)
- list or count *thread summaries*, for "is anything still running?" gates in triggers
- spawn a new *thread* with `lucidos spawn-thread`: a chat thread, or a *coding-agent thread* on a repo or an app folder. `--coding-agent <backend>` picks the backend, `--folder data/apps/<id>` targets an app worktree
- subscribe the calling thread to an event instead of polling, and finish. The engine re-opens the thread when the event lands: `lucidos await-event`
- read what this thread is subscribed to, and stop watching: `lucidos event-waits list` / `lucidos event-waits cancel`
- run work longer than one foreground call, and poll it (`lucidos background-task run --poll`, then `wait <id>`) or be re-opened when it finishes (`run` alone)
- list pending and applied *changes* (`lucidos changes list`), and apply a pending one: `lucidos changes apply <id>`
- read system-knowhow and user knowhow: `lucidos knowhow list` / `lucidos knowhow read <id>`. An *app coding-agent thread* cannot see `system-knowhow/`, so this is how it pulls app-building guides
- call an external API configured in `data/config/apis.json`. The engine injects the auth header, so the credential never appears in the script
- send a push notification to the user without an LLM thread

The CLI is a thin Rust wrapper around the engine's HTTP API and filesystem conventions. For app UIs, see the JS [`lucidos.data.*`](./js-sdk.md) reference. Scripts always prefer the CLI over hand-rolled HTTP calls to the engine.

Free-text options accept values that start with a hyphen, for example `--message "- bullet"` for `lucidos notify`. The option consumes the next token as its value even when that token spells a flag. Supply the value before passing another option.

## `lucidos prepare-question`

Use this in an agent thread to bind domain events to a question card. Pass a JSON
object on stdin with `question`, two to four `options`, and optional `multi_select`.
The command records the card and prints a `qcard-…` id. It does not show the card
or wait for an answer.

<!-- domain-event: RepositoryDecisionRecorded: Example of an event bound to a repository-script question option. -->

```sh
lucidos prepare-question <<'JSON'
{
  "question": "Approve the repository decision for revision abc123?",
  "options": [
    {
      "label": "Approve",
      "emits": {
        "event_type": "RepositoryDecisionRecorded",
        "payload": {"revision": "abc123"},
        "digest": "abc123"
      }
    },
    "Request changes"
  ]
}
JSON
```

Ask your question tool with the printed id as the only question text. On Claude
Code, give the tool two placeholder options with labels and descriptions.
Ask from the thread that prepared the card. Lucidos shows the stored card and
the tool waits for the answer. The Claude Code result names the answer by card
id, not by the stored question text.

If the question tool fails, ask again with the same id. An answered card returns
its answer. If the card is still open, end your turn and let the owner answer it.
Never prepare a new card for an unchanged decision.

`emits` takes a domain event name and JSON object payload. Optional `digest`
and UUID `ref_event_id` go in the recorded payload. A verified device pick
commits the event with the answer. Free text and cancellation emit no option
event. Use `lucidos ask-permission` when the operation needs a permission request.

## Parts

This doc is split into parts so each one fits a coding agent's tool output. Load the part that covers what you need.

| Part | Covers |
|---|---|
| `system-knowhow/lucidos-cli/scoreboard-lab-results` | Build and browser lab event payloads, deferrals, and host fingerprints |
| `system-knowhow/lucidos-cli/waiting-through-an-engine-restart` | Waiting through an engine restart; Never post to the engine API as the user, and never route around a tool; When to use this; Subcommands (`lucidos help`; `lucidos workspaces`; `lucidos workspaces list [--json]`; `lucidos workspaces targets [--via <gateway>]`; The broker verbs; `lucidos workspaces review [--port <port>]`) |
| `system-knowhow/lucidos-cli/subcommands` | Subcommands (continued) (Hidden: `lucidos coding-agent-diff-hook`; Hidden: `lucidos merge-driver`; Hidden: `lucidos cc-agent-guard`; Hidden: `lucidos cc-question-guard`; Hidden: `lucidos cc-bash-guard`; Hidden: `lucidos workspace-refusal-hook`; Hidden: `lucidos pi-gate`; `lucidos data path <relative> [--mkdir]`; `lucidos data write <relative> [--from <local-path> \| -]`; `lucidos data-store add <name> <source-dir>`; `lucidos events emit <EventType> --payload <json> [--summary <str>]`; `lucidos events query [--type T] [--since iso] [--until iso] [--thread-id UUID] [--before-event-id UUID \| --after-event-id UUID] [--limit N]`; `lucidos events count [--type T] [--since iso] [--until iso] [--thread-id UUID]`) |
| `system-knowhow/lucidos-cli/subcommands-2` | Subcommands (continued) (`lucidos diagnostic-log`; `lucidos diagnostic-bundle` (send, fetch, import, list, query, delete); `lucidos threads get --thread <uuid>`; `lucidos threads messages --thread <uuid>`; `lucidos threads liveness --thread <uuid>`; `lucidos threads list [--active \| --status <list>] [--source <list>] [--limit N] [--parent <uuid> \| --my-children] [--has-draft [false]] [--change-state <state>]`; `lucidos threads count [--active \| --status <list>] [--source <list>] [--parent <uuid> \| --my-children] [--has-draft [false]] [--change-state <state>]`; `lucidos threads drafts [--thread <uuid>] [--limit N]`; `lucidos threads submit-draft --thread <uuid> --revision <N> --epoch <N> [--retry-key <uuid>]`; `lucidos threads held-messages [--limit N]`; `lucidos threads search <query> [--limit N]`) |
| `system-knowhow/lucidos-cli/subcommands-3` | Subcommands (continued) (`lucidos threads follow-up --thread <child-uuid> --message <M> [--event-id <E>] [--urgent]`; `lucidos threads detach --thread <child-uuid>`; `lucidos threads child-reports`; `lucidos threads archive --thread <current\|uuid>`; `lucidos threads context-ceiling <ceiling> [--thread <uuid>]`; `lucidos threads hold --reason <why> [--thread <uuid>]`; `lucidos threads resume [--thread <uuid>]`; `lucidos threads create-draft --text <T> [--image <path> ...] [--mode lucidos\|claude-code] [--repo <id> \| --app <id>] [--coding-agent <backend>] [--model <M>] [--provider <P>] [--effort <E>] [--retry-key <K>]`) |
| `system-knowhow/lucidos-cli/subcommands-4` | Subcommands (continued) (`lucidos spawn-thread --to <WS> --message <M> [--image <path> ...] [--coding-agent <backend>] [--folder <path> \| --repo <name>] [--relation child\|top] [--wake-mode <mode>] [--integrated] [--title <T>] [--model <M>] [--coding-agent-model <M>] [--reasoning-effort <level>]`; `lucidos intelligence-ladder [--thread <thread> \| --surface <chat\|claude-code\|codex\|pi>] [--via <gateway>] [--to <workspace[@remote]>] [--json]`) |
| `system-knowhow/lucidos-cli/subcommands-5` | Subcommands (continued) (`lucidos repair-oauth-history`; `lucidos snapshot`; `lucidos model-prices`; `lucidos ask-permission <action> --thread <uuid> --reason <R>`; `lucidos ask-permission <action> --trigger <id> --reason <R>`; `lucidos await-event --on <EventType> [--on <EventType> ...] [--condition <JSON>] --timeout-secs <N> --reason <R>`) |
| `system-knowhow/lucidos-cli/subcommands-6` | Subcommands (continued) (`lucidos background-task run [--poll] [--description <T>] [--timeout-secs <N>] -- <command>` / `wait <task_id> [--max-secs <N>]` / `output <task_id>` / `stop <task_id>`; `lucidos confinement-tests run [--hold-secs <N>]`; `lucidos build-slot [--label <T>] [--max-wait <SECS>] -- <command>` / `--status` / `--set-capacity <N>` / `--reset-capacity`; Hidden: `lucidos build-slot --lease`; Hidden: `lucidos cli-surface --out <DIR>`; `lucidos ps [options]`; `lucidos event-waits list` / `lucidos event-waits cancel [--wait-id <ID>] [--on <EVENT_TYPE>] [--all]`) |
| `system-knowhow/lucidos-cli/subcommands-7` | Subcommands (continued) (`lucidos react <emoji> [--remove]`; `lucidos request-read yes\|no`; `lucidos expect-wake <duration> --reason <R>`; `lucidos wake-parent yes\|no`; `lucidos notify --title <T> --message <M> [--app-id <APP>] [--tap <T>] [--thread-id <UUID>] [--event-id <UUID>] [--fragment <FRAG>]`; `lucidos notifications list \| read --id <uuid> \| read-all`; `lucidos preferences get \| set --key <K> --value <V> \| reset --key <K>`; `lucidos triggers list \| create \| update \| delete \| run`; `lucidos trigger-groups list \| create \| rename \| reorder \| delete`; `lucidos apps list \| get --id <id> \| update \| delete`; `lucidos thread-queue list \| run-now --entry-id <uuid> \| drop --entry-id <uuid>`) |
| `system-knowhow/lucidos-cli/subcommands-8` | Subcommands (continued) (`lucidos memory stats \| entries [...] \| search --q <Q> [--limit N] \| source [--source-id UUID] [--source-type T] [--path P] [--commit C] \| correct-by-id --id <UUID> [--correction <TEXT>]`; `lucidos recall zoom --id <ID> [--n N] [--thread T] \| find --query <Q> [--limit N] [--thread T] \| search --text <WORDS> [--limit N] \| date --id <ID> [--thread T]`; `lucidos widgets list \| size --app-id <ID> --size S [--thread-id T] [--params JSON] \| fit --app-id <ID> [--thread-id T] \| make-reusable --app-id <ID> \| stop-reusing --app-id <ID> \| dashboard [--dashboard D] \| dashboard-add --app-id <ID> [--dashboard D] [--params JSON] [--label L] [--size S] \| dashboard-remove --app-id <ID> [--dashboard D] [--params JSON] \| arrange [--dashboard D] --tiles JSON`; `lucidos env-vars list \| set --name <NAME> --value <V> \| delete --name <NAME>`; `lucidos models list \| add --id <id> (--provider <p> \| --routes <JSON>) [--label L] [--sort-order N] [--context-window N] [--vision true\|false] \| update --id <id> [...] [--reason R] \| delete --id <id> [--reason R]`; `lucidos repositories list`; `lucidos permissions list [--all] \| revoke --permission-id <uuid>`) |
| `system-knowhow/lucidos-cli/subcommands-9` | Subcommands (continued) (`lucidos permissions batch --items '<json>'`; `lucidos pinned-apps list --device-id <ID> \| pin \| unpin --app-id <ID> --device-id <ID>`; `lucidos browser forget-login --domain <DOMAIN>`; `lucidos hooks list \| choices \| arm \| disarm \| remove`; `lucidos mcp list \| enable \| disable \| start \| stop \| remove`; `lucidos changes list [--sub-threads-of <uuid> \| --my-sub-threads]`) |
| `system-knowhow/lucidos-cli/subcommands-10` | Subcommands (continued) (`lucidos changes apply <change-id>`; `lucidos landing`; `lucidos landing setting`; reading the Software Factory main check; `lucidos hardened mark [--tier fast\|full] [--review-cycle LABEL]` / `query` / `sha` / `tier` / `expected-tier` / `base` / `reviewed-heads`; `lucidos hardened coverage [--review-cycle LABEL]`; `lucidos planned start [--kind design\|implementation]`) |
| `system-knowhow/lucidos-cli/subcommands-11` | Subcommands (continued) (`lucidos planned mark (--plan <path> \| --simple "<reason>" \| --security-fix "<reason>" --files <csv>)` / `lucidos planned approve [--plan-only]` / `lucidos planned state`; `lucidos successor offer --at <name> [--progress <done>/<total>] [--ask \| --default-floor]`) |
| `system-knowhow/lucidos-cli/subcommands-12` | Subcommands (continued) (`lucidos successor start --narrative <file>`; `lucidos frontend-preview start [--thread-id <uuid>]` / `lucidos frontend-preview stop` / `lucidos frontend-preview status`; `lucidos knowhow list`; `lucidos knowhow read <id>`) |
| `system-knowhow/lucidos-cli/subcommands-13` | Subcommands (continued) (`lucidos proxy <name> [path] [-X METHOD] [-H "Hdr: val"] [-d body \| --data-stdin] [-i] [--fail] [--single-attempt]`; `lucidos handshake list` / `lucidos handshake approve <path>`; `lucidos credentials list [--name <N>] [--json]` / `lucidos credentials set-base-urls --name <N> [--auth-type <T>] --url <U> ...`; `lucidos credentials raw-uses [--json]`) |
| `system-knowhow/lucidos-cli/subcommands-14` | Subcommands (continued) (`lucidos claude-gateway status [--json]` / `sign-in [--url <U>]` / `sign-out`; `lucidos migrate-claude-profile`; `lucidos chatgpt-plan status [--json]` / `sign-in` / `sign-out [--forget-account]`; `lucidos github-copilot status [--json]` / `sign-in` / `sign-out`; `lucidos pair` (mint a code that lets a device in); `lucidos approvals confirm <code> [--port <P>]`; `lucidos devices list \| revoke <id> \| revoke --all`; `lucidos external-address show \| set <origin> \| clear`; `lucidos tls trust \| forget`; `lucidos tls status [--port <P>]`; `lucidos update-channel show \| list \| set \| add \| remove`; `lucidos trust-program <docker\|op> [--path FILE]`) |
| `system-knowhow/lucidos-cli/subcommands-15` | Subcommands (continued) (`lucidos webhooks list \| create \| update --id <id> \| delete --id <id>`; `lucidos workspace-prompt-footprint show`; `lucidos review spawn --base <ref> --head <ref> [--repo <name>] [--prompt <text> \| --prompt-file <path>] [--families <list>] [--scope full\|delta] [--tier light\|standard\|deep] [--max-rounds <n>]`; `lucidos terminal suggest --command <line> [--label <text>]`); `lucidos mail` (`folders`, `folder`, `sync`, `find`, `read`, `seen`, `unread`, `archive`, `trash`, `restore`, `attachment`, `send`); Workspace resolution; Common patterns (Write an artifact and emit a completion event; Call an external API and persist the response; Idempotent skip-if-already-done); How the CLI ends up on PATH; Implementation |
