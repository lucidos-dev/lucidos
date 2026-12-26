# 0861: Managed coding agent installs and updates

- **Status**: Accepted
- **Date**: 2026-12-04
- **Amended by**: [0863](0863-drift-gated-managed-agent-updates.md) governs
  version selection for automatic and default manual updates.
- **Amended by**: [0885](0885-unified-managed-coding-agent-updates.md) unifies managed updates for all four coding agents.

## Context

Lucidos could install its pinned Pi release from Settings. Claude Code and
Codex depended on a separate install on the engine host. An owner needs to
install and update those agents from the workspace, including from a remote
client. An update must preserve the release paths that running sessions use.

## Decision

Generalize the [Pi installer](0831-pi-as-third-coding-agent.md) to manage
Claude Code and Codex. Each driver resolves an official release for the
engine host. Pi keeps its compiled pin and its existing install flow.

1. Download release metadata and artifacts over HTTPS. Verify the exact size
   and SHA-256 published for each Claude Code and Codex artifact before
   making it executable or extracting it. Pi uses the compiled archive
   digest. Verification or layout errors leave the previous release active.
2. Stage the verified payload and receipt under the agent's Lucidos home
   directory. Publish an immutable `releases/<id>/` tree and atomically swap
   `current`. The receipt holds the upstream version and digest. The
   on-disk install lock serializes mutations across workspaces. A spawn
   resolves the release path and keeps using it through subsequent updates.
3. Resolve an explicit custom binary path first, the managed release next,
   and a detected external install last. Leave external installs untouched.
   Disable Claude Code's own updater when launching a managed copy.
4. Use the [owner-device gate](../glossary.md#owner-device-gate) for install,
   update, remove and skip operations. The
   [OS sandbox](0645-agent-subprocesses-run-in-an-os-sandbox.md) grants
   agents read and execute access to managed binaries and denies writes.
   Pi profiles remain private to their respective sessions.
5. Store the skip per workspace and exact target version. Automatic updates
   are off by default. An opted-in workspace updates only a newer, unskipped
   release of an agent it already resolves as managed. Recheck that managed
   copy under the install lock. The shared disk cache supplies display hints.
   Installation resolves release metadata independently.

## Rationale

Claude Code publishes a platform executable with its size and digest in
Anthropic's release manifest. Codex publishes a complete platform package
with the size and digest in GitHub release metadata. Use the complete
`codex-package-<target>.tar.gz` archive and validate its manifest and
required executables. It carries `codex-code-mode-host` and
`codex-exec-server` beside the CLI. See the
[upstream package layout](https://github.com/openai/codex/blob/main/scripts/codex_package/README.md).

## Consequences

Owners can install or update from Settings and act on pending updates from
the header. The installer supports macOS and Linux on arm64 and x64.
Releases are shared by workspaces using the same Lucidos home on an engine
host. Explicit removal clears the retained release trees for that agent.

## Alternatives considered

- **Codex's single-executable archive.** It omits the packaged code-mode host
  and executor required by the full distribution.
- **Run a vendor updater or a package manager.** It can mutate an executable
  in place and bypass the managed install lock and verification.
- **Update external binaries automatically.** Those installs belong to
  the owner or their package manager. The workspace can show available
  versions and the owner can choose to install a managed copy.
