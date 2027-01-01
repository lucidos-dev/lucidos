# Lucidos

<!--pitch-start-->
One agent that manages your coding agents, and builds and runs your apps and automations.

Lucidos runs Claude Code, Codex, Pi and Copilot CLI side by side on your own machine. The apps you describe run in the same place, on your own data, with nothing to deploy. It tells you when it needs you. Answer from your phone.
<!--pitch-end-->

- **Apps beside chat.** Describe an app in chat and use it in the same window, on your own data.
- **Automations that hand work on.** A trigger runs on a schedule or an event and can give work to a coding agent.
- **One list for every agent.** See which threads are working, waiting on you, or ready for review.
- **A worktree per thread.** Coding-agent threads on a registered repository work in separate checkouts.
- **Answer from your phone.** Set up push to get notified when a coding agent asks a question or requests permission.
- **Review the diff.** On your own repository, you decide what to merge and push.
- **Yours.** MIT licensed, no Lucidos account, and [no telemetry](PRIVACY.md). Use your own provider credentials or a local model.

```bash
curl -fsSL https://lucidos.dev/install.sh | sh
```

Install on macOS or Linux, or download the signed [desktop app](https://github.com/lucidos-dev/lucidos/releases/latest) for Apple Silicon. Lucidos installs the four agent CLIs on request and verifies each download.

**Lucidos is built this way.** A coding agent proposes a change to Lucidos's source. A person reviews the diff and applies it. That loop produced more than 120 releases since April 2026. This repository is the release mirror, with one commit per release. See [Contributing](CONTRIBUTING.md) for where development happens.

Pre-1.0. No Windows build.

## Apps and automations

<!--intro-start-->
Lucidos builds and runs the apps and automations you describe. They run together with the assistant in one workspace, and share its data, memory and connected accounts. Describe an app in chat and you are using it seconds later, in the same window, wired to your own data. Ask for a change and it changes while it keeps running. No build step, no deploy, no separate service to stand up.

> *If you can describe it, it exists*

Everything lives on your own machine: the apps, the automations, the files, the data, the memory, and the accounts you connect. You connect a service once, and the proxy adds the key to each call, so an app never sees it. Because everything shares one workspace, the twentieth thing you build costs less than the first: it already knows what the others learned. The assistant writes what it learns into knowhow, and it can split a big job across parallel threads. Researching a topic, keeping the findings, building an app on them and pulling outside data on a schedule is one flow, not four tools.

Chat sits beside the work in a split view on desktop, and as a pane you swipe to on mobile. You never leave your work to talk to it. So the loop that makes an app better runs while you are using it: you spot the thing, you say it, the app changes under you and keeps running. That loop is the same on a phone. It asks for no editor, no build, no redeploy, and no permission to read code, though knowing what is going on underneath is still an advantage. The prompt is the main interface, and the models are configurable and swappable.

You own the data. It lives in a local Postgres event store, or as git-versioned artifacts you can read without Lucidos. You decide what runs. Once you create a trigger, it runs unattended, on a schedule or when an event happens. It can run a script, start the assistant, or hand a job to a coding agent.
<!--intro-end-->

[![A half-marathon training app, described in chat and running live beside it, reading this morning's Oura readiness](docs/screenshots/readme-hero.png)](https://www.youtube.com/watch?v=hNN5bL1nq7k)

<sub>The same loop on a personal app: a training plan described in chat, running beside it, reading this morning's Oura readiness.</sub>

<sub>Second demo, 35 seconds: [one question, every model at once, with the bill landing live](https://www.youtube.com/watch?v=k_zvG1JiCBU). A dashboard app built inside the workspace it reports on, filling in over the same event stream the engine emits when it bills a model call.</sub>

---

<!--quickstart-start-->
## Install

Two ways in, both first-class.

**macOS: the desktop app.** Download the latest
[**`Lucidos_<version>_aarch64.dmg`**](https://github.com/lucidos-dev/lucidos/releases/latest)
from the releases page, open it, and drag Lucidos to Applications. It is signed
and notarized by Apple (no Gatekeeper warning, no `xattr` dance), bundles
PostgreSQL 18 + pgvector, the engine, and the UI, and auto-updates from GitHub
Releases. Nothing else to install: no terminal, no Docker, no Rust or Node.
Apple Silicon only today.

**macOS or Linux: the one-liner.** On a clean machine:

```bash
curl -fsSL https://lucidos.dev/install.sh | sh
```

This is the headless path: the same engine and UI served in your browser, plus
an always-on background service. It is also the only path on Linux.

By **default** the installer DOWNLOADS the prebuilt headless runtime for your
platform (the engine, the gateway, the frontend, and a relocatable PostgreSQL 18
+ pgvector, all bundled), verifies its `sha256` checksum, extracts it under
`~/.lucidos/runtime/`, and **registers the bundled gateway as an always-on user
service** (a launchd LaunchAgent on macOS, a systemd `--user` unit on Linux) so it
survives terminal-close + reboot and restarts on failure. The gateway provisions
the embedded Postgres and supervises the engine, the same model as the macOS
`.app`. No Docker, no Rust/Node, no clone, no compile. First run is seconds, not
minutes. It opens at <https://localhost:5252>, once you trust its *local
certificate*: the installer does that in a desktop session, and
`lucidos tls trust` does it any time. Pass `--no-service` to run it in the
foreground instead (Ctrl-C to stop).

**Read it before you run it.** `install.sh` is one self-contained script: it
fetches no helper code, only the release artifacts. A reader can diff
lucidos.dev's copy against the tagged file on GitHub. From the version named by
`LUCIDOS_FIRST_SIGNED_VERSION` in the script, each release ships a signed
`SHA256SUMS`. The installer verifies it with `openssl` against public keys baked
into the script, and refuses the release if the check fails. Without `openssl`, it
warns and uses the checksum alone. The key fingerprints are in
[`SECURITY.md`](https://github.com/lucidos-dev/lucidos/blob/main/SECURITY.md), and the design and its limits in
[ADR 0889](https://github.com/lucidos-dev/lucidos/blob/main/docs/adr/0889-self-contained-installer-signed-checksums.md).

One more way to get the headless runtime:

- **Install a tarball you built yourself** with
  [`scripts/build-headless.sh`](https://github.com/lucidos-dev/lucidos/blob/main/scripts/build-headless.sh):
  ```bash
  ./install.sh --from-tarball /path/to/lucidos-<version>-<triple>.tar.gz
  ```
  It verifies the adjacent `.sha256` (fail-closed on mismatch), extracts, and
  launches, fully offline. For a tarball downloaded from a signed release, keep
  that release's `SHA256SUMS` and `SHA256SUMS.sig` beside it to check the
  signature too.

**Running from source is not a third way to install Lucidos: it is how you work
*on* Lucidos.** Neither shipped runtime carries the platform's own source, so
neither can change it; a source checkout can, and that is the point of this
path. Lucidos then works on its own code, proposing each change as a diff in an
isolated git worktree for you to review and Apply. The whole loop, prerequisites
included, is documented under
[**Develop Lucidos**](https://docs.lucidos.dev/develop/). The one-command
bootstrap for it is:

<!--devbootstrap-start-->
```bash
curl -fsSL https://lucidos.dev/install.sh | sh -s -- --dev
```

`--dev` (alias `--source`, or `LUCIDOS_FROM_SOURCE=1`) bootstraps the toolchain
(Rust, Node, Docker, build deps), clones the repo to `~/lucidos`, compiles the
engine from source (a **release** build, typically **10–20+ minutes** on a clean
machine; `LUCIDOS_DEBUG_BUILD=1` for a faster debug build), and starts the stack
via `scripts/run.sh`.
<!--devbootstrap-end-->

If a download fails, pass `--version <older-version>` to install an earlier release.

The installer is idempotent, safe to re-run. The download/tarball paths skip an
already-extracted runtime for the same version unless you pass `--force`; `--dev`
reuses an existing checkout, build, and workspace.

**Linux prerequisites.** The prebuilt Linux tarballs are built against the
Ubuntu 22.04 baseline, so they run on glibc 2.35+ distros (Ubuntu 22.04+,
Debian 12+, Fedora 36+, RHEL/Rocky/Alma 10+). RHEL 9 and its rebuilds are
**below** the floor: EL9 pins glibc 2.34 for its whole lifecycle. The installer
runs the extracted gateway once and refuses any too-old host at install time
with a clear message; build from source there instead (`--dev`). Two host packages are expected at
runtime and warned about when missing: `git` (coding-agent threads + repository
features) and `ca-certificates` (outbound TLS: LLM providers, the
embedding-model download, web push). `python3` is optional (script tooling).
PostgreSQL bundles its non-glibc shared libraries, including libxml2, with
relative search paths. Linux builds require `patchelf`, `binutils`, and the
runtime library packages listed in `.github/workflows/release-tarballs.yml`.

**Remote access & push notifications.** The gateway listens on **localhost
only** by default (the secure posture), over HTTPS with the local certificate.
Only its own machine trusts that certificate, so an SSH tunnel to `localhost`
does not work. Browsers grant service workers (and with them **push
notifications + PWA install**) only on a *secure origin*, so to use Lucidos
from other devices:

- `tailscale serve --bg 5252`: trusted HTTPS on your tailnet.
- From a second computer with Lucidos: pair this gateway in Settings → Access →
  Remote gateways.
- Or expose it directly:
  `./install.sh --bind all --tls-cert <cert.pem> --tls-key <key.pem>`.
  `--bind` writes the machine-global `network.toml` in the private subtree (the same knob
  as the picker's Settings → Network access); the TLS pair makes the gateway
  serve https (push needs a certificate your browsers trust). A bare
  `--bind all` without TLS serves the app over `http://<host>`, usable, but
  browsers will not grant push/PWA there.
- Through a route you run (a reverse proxy, WireGuard, a company VPN):
  `./install.sh --external-address https://lucidos.example.com`. It writes
  this gateway's *external address* into the same `network.toml`, and pairing
  QRs then point there ahead of the tailnet. Change it later in Settings →
  Access → External address or with `lucidos external-address`;
  `LUCIDOS_EXTERNAL_ADDRESS` in the gateway's environment overrides both.
- From another Lucidos: pair the two gateways. On the machine being opened,
  choose **Add gateway** under **Settings → Access → Paired gateways**, or run
  `lucidos pair --gateway`. On the opening machine, **Add a remote gateway**
  takes the HTTPS address and the secret. The workspaces then list as
  `<slug>@<name>` for every device paired with the opening gateway.
  See [`Paired gateways`](https://github.com/lucidos-dev/lucidos/blob/main/system-knowhow/remote-access/settings-access-2.md#paired-gateways).

**Always-on service & multiple gateways.** The default install registers a
**user-level service** named after the instance. On macOS a launchd LaunchAgent
`com.lucidos.gateway.<name>` at `~/Library/LaunchAgents/`, on Linux a systemd
`--user` unit `lucidos-gateway-<name>.service` at `~/.config/systemd/user/`
(`RunAtLoad`/`KeepAlive` ≈ `Restart=always`; logs at `<prefix>/<name>/logs/` on
macOS, or `journalctl --user -u lucidos-gateway-<name>` on Linux). On Linux it
also runs `loginctl enable-linger` (best-effort, may prompt for `sudo`) so the
service survives logout/reboot. **No supported service manager** (e.g. a container
without a user systemd session) → it degrades to a foreground launch with a clear
message. You can run **several gateways side by side** as named *instances* that
share the one downloaded runtime but each get their own data dir
(`<prefix>/<name>/`), service, and port:

```bash
./install.sh                         # the 'default' instance (auto-picks a free port if 5252 is taken)
./install.sh --name test --port 5300 # a second, independent gateway
./install.sh --name test --port 5400 # move 'test' to a new port (the port is a mutable property)
```

The instance name is the stable identity; the **port is a property you can
change** on a re-run. This is how a terminal install coexists with a dev gateway
and the packaged `.app`.

**Workspace files.** The packaged app and headless gateway put new managed
workspaces in `~/.lucidos/workspaces/<slug>/`, outside private gateway data.
The folder name can have a collision suffix without changing the workspace
address. Adopted folders stay where you registered them. On upgrade, the
gateway moves a legacy managed workspace when nothing is running in it. A
running workspace moves on its next restart.

A Claude Code session whose transcript cannot be verified never blocks the
move. It starts fresh in the moved workspace, and its thread history stays in
the events. When a move cannot happen, the app shows a card with the reason
and a **Retry move** button.

**Manage / uninstall.** List instances, then stop + remove one (or all). Data is
**kept** unless you pass `--purge`:

```bash
./install.sh --list                   # or: ./uninstall.sh --list
./uninstall.sh --name test            # stop + unregister 'test'; KEEP its data
./uninstall.sh --name test --purge    # also delete its data dir
./uninstall.sh --all --purge          # remove every instance + the shared runtime
```

`./install.sh --uninstall [--name <name>] [--all] [--purge]` is the same thing
(it delegates to `uninstall.sh`).

> **`--purge` is irreversible and asks for no confirmation.** An instance's data
> dir (`<prefix>/<name>/`) is not installer scratch: it holds the **embedded
> PostgreSQL cluster** (every thread, message, memory and setting of every
> workspace that gateway serves). Purge also removes that install's verified
> managed workspace folders, including legacy folders still inside its data dir.
> It does not delete adopted folders or another install's workspace files.
> Back up anything you want to keep.

If you put an instance's data elsewhere with `LUCIDOS_GATEWAY_DATA`, `--purge`
deletes that folder only when you name it again. Without it, nothing changes and
the exact command is printed.

Upgrade the installed runtime first if it cannot verify ownership. `--all --purge`
purges every headless instance and removes the shared runtime after every purge
succeeds. A bare uninstall stops and removes the service but keeps your data.
Use `--list` to inspect without changes.

Installed via the one-liner, so you have no checkout? The front door serves the
uninstaller beside the installer. Pass the same flags after `sh -s --`:

```bash
curl -fsSL https://lucidos.dev/uninstall.sh | sh -s -- --list
```

**Pick your LLM provider** (optional). With no credentials the runtime boots into
a clear no-provider onboarding state (`--dev` boots in `mock` mode); configure a
real provider in **Settings → Providers** afterwards. To wire one up at install
time, pass it through the pipe:

```bash
# OpenAI (GPT models)
curl -fsSL https://lucidos.dev/install.sh | OPENAI_API_KEY=sk-… sh

# Vertex AI (Claude / Gemini), also run `gcloud auth application-default login`
curl -fsSL https://lucidos.dev/install.sh | VERTEX_PROJECT_ID=my-gcp-project sh
```

Knobs (all optional; flags or environment variables, see `install.sh --help`):

| | |
|---|---|
| `--name` / `LUCIDOS_INSTANCE` | instance name (default `default`); its data lives at `<prefix>/<name>/` |
| `--version` / `LUCIDOS_VERSION` | version to download (default: the repo `RELEASE` when run from a checkout, else a baked default) |
| `--base-url` / `LUCIDOS_RELEASE_BASE_URL` | where `lucidos-<version>-<triple>.tar.gz` + `.sha256` live, with the release's `SHA256SUMS` + `SHA256SUMS.sig` (default: the GitHub Releases path for `v<version>`) |
| `--prefix` / `LUCIDOS_PREFIX` | install prefix (default `~/.lucidos`); the **shared** runtime extracts to `<prefix>/runtime/lucidos-<version>-<triple>/`. A re-run without it keeps the service's prefix |
| `--port` / `LUCIDOS_PORT` | the instance's gateway port (default `5252`; a new instance auto-picks a free port if it's taken). Pinning it sets/changes that instance's port |
| `--no-service` / `LUCIDOS_NO_SERVICE=1` | run in the foreground instead of registering a service |
| `--force` / `LUCIDOS_FORCE=1` | re-download / re-extract the runtime even if already installed |
| `--no-launch` / `LUCIDOS_NO_LAUNCH=1` | install without starting the gateway |
| `--uninstall` / `--list` / `--all` / `--purge` | manage instances (see above); `--purge` also deletes data |
| `LUCIDOS_GATEWAY_DATA` | the instance's data folder (registry + embedded Postgres; default `<prefix>/<name>`). A re-run without it keeps the folder the service already uses |
| `--dev`-only | `LUCIDOS_HOME` (clone dir, default `~/lucidos`), `LUCIDOS_WORKSPACE`, `LUCIDOS_REF`, `LUCIDOS_DEBUG_BUILD`, `LUCIDOS_SKIP_DEPS` |

Prefer to drive the setup yourself? The manual path is below.
<!--quickstart-end-->

### Desktop app (.dmg): building it yourself

The shipped `.dmg` is on the [releases page](https://github.com/lucidos-dev/lucidos/releases/latest)
(see **Install** above); this section is for building your own. It is a
self-contained macOS app bundling PostgreSQL + pgvector, the engine, and the UI,
with auto-update from GitHub Releases ("update available → restart"). Build it
locally with `./scripts/build-dmg.sh` (needs `cargo install tauri-cli`); see
[`docs/desktop-app.md`](docs/desktop-app.md) for the build + signing +
notarization + release runbook, and [ADR 0012](docs/adr/0012-self-contained-desktop-app.md)
for the architecture.

---

<!--devsetup-start-->
## Prerequisites

- **Rust** (stable toolchain)
- **Docker** (for PostgreSQL + pgvector)
- **Node.js** (for Vite frontend dev server)
- **ShellCheck 0.11.0 or later** for shell lint
- **Python 3 with venv and ensurepip** for Python runtime tests
- **Playwright Chromium headless shell** and its shared libraries on Linux
  for browser tests in the frontend suite
- **An LLM provider** (Anthropic, OpenAI, OpenRouter, xAI, Vertex AI, or a local
  OpenAI-compatible endpoint such as Ollama / LM Studio / vLLM). Configure it in
  **Settings → Providers**, or via the environment variables below.
  The same screen also offers **OpenCode Free**, a keyless tier that needs no
  account and no key. It is off by default, and the toggle explains the terms.

Run `./scripts/dev-prerequisites.sh --all` to provision the pinned ShellCheck
and Chromium headless shell when needed. It prints install commands for
missing system packages.

## Dev Setup

```bash
# First launch: build, then start with a workspace directory
./scripts/web-dev.sh -w ~/workspaces/dev -b

# Later launches of the version already built
./scripts/web-dev.sh -w ~/workspaces/dev

# Write the generated files (the launchers and Vite run it for you)
./scripts/codegen.sh

# Other scripts
./scripts/stop.sh -w ~/workspaces/dev   # Graceful shutdown
./scripts/restart.sh -w <ws>   # Stop and start
./scripts/status.sh            # Check health
```

This starts one shared PostgreSQL Docker container, builds/runs the Rust engine natively, starts the shared workspace gateway, and runs a frontend build watcher. Each workspace gets its own engine port and its own database (`lucidos_<slug>`) inside the shared Postgres cluster, so multiple workspaces can run concurrently without one Postgres container per workspace.

### Protected builds

Agents can write your checkout. So `web-dev.sh` builds and runs Lucidos from a protected copy under `~/.lucidos/private/source-builds/`, which they cannot write ([ADR 0969](docs/adr/0969-source-builds-run-from-a-protected-store.md)).

- **The first launch** shows the address of `origin`, your commits that it lacks and your uncommitted files. It asks once before it builds. It also copies the Rust toolchain and starts with empty caches, so it takes longer.
- **To see an edit you made by hand,** launch again with `-b`. Saving a file does not rebuild the app. For frontend work, a thread's frontend preview updates as you save.
- **For a private HTTPS origin on Linux**, open **Settings → Accounts → Credentials** in the workspace that verifies the build. Add a Git credential for the confirmed clone URL. The next check retries automatically. A successful sync alone does not prove which commits came from origin. [ADR 0974](docs/adr/0974-linux-private-origin-verification.md) explains the Linux scope.
- **A commit you make on `main`** waits for you. The app lists it with **Trust and build**, and the next launch asks about it.
- **"Relaunch Lucidos to finish a security update"** means the running version still builds in the checkout. Run the shown command once.

The old `.launch/` and `target/launch-tree/` folders in the checkout are no longer used by your own stack. You can delete them once every workspace has relaunched.

On Linux, an AppArmor profile for `<checkout>/.launch` no longer matches a protected source engine. If AppArmor blocks the agent sandbox, open **Settings → Permissions → Agent sandbox** for the running path and the profile or refused step. For a new profile, save it under the shown filename in `/etc/apparmor.d/`, run the shown `sudo apparmor_parser -r` command, then restart the workspace. See [When AppArmor blocks the mount namespace](system-knowhow/agent-sandbox/apparmor-mount-namespace.md#when-apparmor-blocks-the-mount-namespace) for install layouts and what the rule grants.

### Ports

The first workspace lands on `17173` for direct engine access: plain `http://`, loopback only, so it answers only on this machine (ADR 0096). The engine holds both `127.0.0.1` and `[::1]` on that port, so no other program can take `localhost` there (ADR 0821).

Each additional workspace gets the next engine-port offset (`17174`, `17175`, …), stored in `~/.lucidos/port-registry` so the same workspace gets the same engine port every run. The shared dev gateway serves workspaces at `https://localhost:5251/<slug>/`, and `LUCIDOS_DEV_GATEWAY_PORT` overrides the port. Dev uses `5251` rather than the packaged app's `5252`, so a dev gateway and an installed `Lucidos.app` coexist.

PostgreSQL uses one shared Docker container (`lucidos-pg-shared`) with one database per workspace. A new container publishes `19432` (or the next free port); a running one keeps its port. The chosen PG port is written to `<workspace>/.lucidos/ports`.

These bases sit off the defaults of common dev tools (Vite `5173`, Postgres `5432`, React `3000`). A workspace from before ADR 0821 keeps its offset and moves to the new base on its next launch, which says so once. A pin between `5173` and `6172` moves to the same offset on the new base.

If the target port is already taken by something else, Lucidos walks forward to the next free offset and persists the new assignment. It does **not** kill the squatter. To pin a specific port:

- `LUCIDOS_VITE_PORT=17273 ./scripts/web-dev.sh -w dev`: env var, one-shot.
- `<workspace>/lucidos.toml`: per-workspace, persistent:
  ```toml
  [ports]
  vite = 17273
  ```

Env var beats `lucidos.toml`. A pinned port is never walked off: a foreign program on it fails the launch. The chosen ports are logged to stderr when `web-dev.sh` starts.

### Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `LUCIDOS_WORKSPACE` | (none) | Workspace directory |
| `LUCIDOS_VITE_PORT` | (none) | Direct engine port, at least `17173`. Overrides the per-workspace offset and `lucidos.toml`. |
| `LUCIDOS_DEV_GATEWAY_PORT` | `5251` | Shared dev gateway port for `/<slug>/` and `/~/` (`5251` keeps dev clear of the packaged app's `5252`). |
| `LUCIDOS_MODEL` | `claude-opus-5-6@default` | LLM model name |
| `VERTEX_PROJECT_ID` | (none) | GCP project (for `claude-*`/`gemini-*`) |
| `VERTEX_REGION` | `europe-west1` | Vertex AI region |
| `OPENAI_API_KEY` | (none) | OpenAI key (for `gpt-*` models). Fallback below a stored `openai` credential; if unset too, the engine auto-detects a key from the Codex CLI's `${CODEX_HOME:-~/.codex}/auth.json` (`apikey` login only). |
| `ANTHROPIC_API_KEY` | (none) | Anthropic key (for direct `claude-*` models). Fallback below a stored `anthropic` credential. Always used as an API key, never as a subscription OAuth token. |

**Per-workspace environment variables:** each workspace can define non-secret variables in **Settings → System → Environment Variables** (DB-backed).
Lucidos loads no `.env` file of its own. Set the variables in the table in the shell that runs `web-dev.sh`.
The engine injects them into Bash, Python, scheduled scripts, triggers, and coding-agent sessions.
Stored credentials instead go through the engine proxy by default (ADR 0698).

Use workspace variables for identity, such as `GH_CONFIG_DIR` or `GIT_SSH_COMMAND`.
Changes affect the next subprocess. Store secrets in credentials.
The engine imports a legacy `<workspace>/data/.env` file into this store at startup.
It removes the file only when everything in it was stored. Otherwise it sends a notification (ADR 0965):

- A file with content the store cannot hold moves to `data/.env.not-imported-<time>`.
- A file that must be read again stays at `data/.env`. That is one Lucidos could not read or save, or one with a name only you may set.
<!--devsetup-end-->

---

## HTTPS for Local Development

The dev gateway always serves `https://localhost:5251/<slug>/` with the *local certificate*, signed by your per-user loopback CA. Trust it once with `lucidos tls trust` (the desktop app's Trust screen does the same). The engine behind the gateway stays plain HTTP on loopback, because the gateway terminates TLS.

[mkcert](https://github.com/FiloSottile/mkcert) is only for the other names: your LAN IP and tailnet hostname, from other devices. When certs are present in `.certs/`, the dev gateway serves them beyond loopback, and a manual `vite serve` uses them too.

### Install mkcert and generate certs

```bash
brew install mkcert
mkcert -install            # adds the CA to macOS trust store + Chrome/Firefox
mkdir -p .certs
mkcert -cert-file .certs/cert.pem -key-file .certs/key.pem \
  localhost 127.0.0.1 ::1 \
  "$(ipconfig getifaddr en0)" \
  "$(tailscale status --self --json | python3 -c "import sys,json; print(json.load(sys.stdin)['Self'].get('DNSName','').rstrip('.'))")"
```

Add your local IP and Tailscale hostname so the cert is valid when accessed from other devices. If your IP changes, regenerate the cert.

### Accessing from iPhone / iPad over Tailscale

The mkcert root CA must be trusted on iOS for HTTPS to work:

1. **Find the CA cert:**
   ```bash
   mkcert -CAROOT   # prints the directory, e.g. ~/Library/Application Support/mkcert
   ```
2. **Transfer `rootCA.pem` to your device**. AirDrop is easiest.
3. **Install the profile:** Open the file on iOS. Go to **Settings > General > VPN & Device Management** and install the downloaded profile.
4. **Enable full trust:** Go to **Settings > General > About > Certificate Trust Settings** and toggle on the mkcert root CA.

After this, Safari and Chrome on iOS will trust your dev server's HTTPS certificate.

### Notes

- **`.certs/` is gitignored**: certs are machine-specific, never committed.
- **HTTP still works.** If `.certs/cert.pem` doesn't exist, Vite falls back to plain HTTP automatically. HTTPS is opt-in.
- **Restart Chrome** after running `mkcert -install` for the first time. Chrome caches the CA store and won't pick up the new root CA until restarted.
- **Service workers require HTTPS** (or localhost). If testing push notifications or PWA features from a mobile device over Tailscale, HTTPS is required.

---

## Architecture

```
┌──────────────────┐     ┌──────────────────┐     ┌─────────────────────────┐
│  Browser / PWA   │────▶│                  │────▶│  Engine (per workspace) │
│  or Tauri window │◀────│     Gateway      │◀────│  + PostgreSQL/pgvector  │
└──────────────────┘     └──────────────────┘     └─────────────────────────┘
```

A gateway fronts one or more workspaces: it provisions Postgres and
spawns/supervises one engine per workspace ([ADR 0014](docs/adr/0014-multi-workspace-redesign.md)).
Several gateways can run side by side as named instances (see **Install** above),
each with its own port, data dir, and service.
A packaged install (`.dmg` or the `curl … | sh` runtime) bundles a relocatable
PostgreSQL and needs no Docker; the dev setup above runs Postgres in Docker
instead.

### Tech Stack

| Component | Choice |
|-----------|--------|
| Language | Rust |
| UI | Web frontend, wrapped by Tauri on the desktop |
| LLM | Anthropic / OpenAI / OpenRouter / xAI / Vertex AI / OpenCode Free / local (configurable) |
| Event Store | PostgreSQL + pgvector |
| Embeddings | fastembed (in-process, local) |
| Execution | Lucidos-managed Python |
| Packaging | Headless tarball + user service, macOS `.dmg`, Docker image |

### Workspace Structure

```
/workspace/
  .lucidos/            # Runtime files, worktrees and protected workspace records
  data/
    artifacts/         # Git-tracked user files
    apps/              # App UIs + their knowhow, intents, scripts, triggers
    knowhow/           # General domain reference docs
    triggers/          # Standalone scheduled/event triggers
    scripts/           # Scripts shared across consumers
    postgres/          # Event store (gitignored)
```

The full placement and ownership rules are in [`docs/taxonomy.md`](docs/taxonomy.md).

### Core Concepts

- **Events**: Immutable, append-only records of confirmed outcomes. The single source of truth.
- **Artifacts**: Versioned outputs (code, documents, apps) stored in Git. Addressable, with provenance.
- **Apps**: persistent UIs you open repeatedly, described in chat rather than scaffolded by hand.
- **Knowhow**: facts, procedures and quirks the agent discovers semantically and loads when relevant.
- **Prompt-first UI**: Everything doable in apps must be doable via the prompt.

<!--invariants-start-->
### Key Invariants

- Events are immutable
- Git commits are consequences, not causes
- No hidden state or silent decisions
- Replay reconstructs truth, not creativity
<!--invariants-end-->

---

## Versioning

Two independent version axes:

- **`RELEASE`** (repo root): the umbrella user-facing version of the Lucidos
  release that bundles all crates. The `RELEASE` file is the source of truth
  for the current number (mirrored by the latest `v<version>` tag on
  [GitHub Releases](https://github.com/lucidos-dev/lucidos/releases)). Think
  Ubuntu 24.04: one number per shipped release, regardless of how the
  individual components inside have moved. Exposed at runtime as
  `lucidos_engine::build_identity().release`, in the `release` field of `/api/health`,
  in the engine's `--version` output, and in the desktop app's control panel.
- **Per-crate `Cargo.toml` versions**: semver per component (lucidos-engine,
  lucidos-app, etc.), bumped on their own cadence by `build.rs`. Visible as
  `engine_version` / `latest_tauri_app_version` in `/api/health`.

### Cutting a Lucidos release

Each release publishes one commit to `lucidos/main`, tagged `v<version>`: a
stripped tree carrying the previous release's published commit as its single
parent, so the mirror's `main` is a linear release history. Per-release notes
live in `CHANGELOG.md`.

---

## Contributing

Contributions are welcome, Lucidos is pre-1.0, so there's plenty to do (and
expect breakage before 1.0). Start with [CONTRIBUTING.md](CONTRIBUTING.md) for
dev setup, the branch/PR flow, commit conventions, and the DCO sign-off
(`git commit -s`) required on every commit. Please also read the
[Code of Conduct](CODE_OF_CONDUCT.md), report security issues privately via
[SECURITY.md](SECURITY.md), and see [GOVERNANCE.md](GOVERNANCE.md) for how the
project is run. Questions and ideas are welcome in
[GitHub Discussions](https://github.com/lucidos-dev/lucidos/discussions).

Proposing something that adds a surface or an integration?
[`docs/philosophy.md`](docs/philosophy.md) is the lens those are held against,
and it names two ideas already settled as a no.

Thanks to everyone who has contributed, see the full list on the
[contributors graph](https://github.com/lucidos-dev/lucidos/graphs/contributors).

## License

Lucidos is released under the [MIT License](LICENSE). © 2026 Kenneth Tiller.
