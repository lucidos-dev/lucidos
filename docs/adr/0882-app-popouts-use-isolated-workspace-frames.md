# 0882: App popouts open the isolated workspace app frame

- **Status**: Accepted, entry-bookmark redirect superseded by [0883](0883-owner-permission-approval-boundary.md)
- **Date**: 2026-12-09
- **Amends**: [0227](0227-app-frames-get-their-own-renderer-process.md), [0231](0231-app-frame-bridged-request-default-deny.md), [0238](0238-app-frame-carries-a-capability-to-its-own-files.md), [0322](0322-html-artifacts-run-at-an-opaque-origin.md), [0726](0726-remote-app-popout-opens-the-shell.md)

## Context

ADR 0227 isolated app frames, but a local app popout still opened the raw entry document on the workspace origin. ADR 0726 moved remote popouts into the shell, where the isolated app has its SDK bridge. A local popout needs the same boundary, particularly for owner-only actions such as diagnostic consent (ADR 0716).

## Decision

Local and remote app popouts open the selected workspace shell at its app landing. The same content-pane app frame, sandbox, and SDK bridge serve the app. The landing carries the app fragment, widget params, and, for a WIP preview, the exact preview thread. A missing preview is shown as an error instead of opening the live app.

ADR 0883 owns a top-level navigation to the old app entry path. It serves an opaque iframe wrapper at the same address, so this ADR no longer redirects that path to the shell landing.

Raw app documents carry enforcing opaque CSP. The app policy preserves the frame's ability to open external popups outside the sandbox. It does not grant same-origin access to app documents. Fetch Metadata chooses what the server returns, not what authority a document has.

## Consequences

A popout no longer gives an app direct workspace fetch, shared shell storage, or an escape from the frame's browser capability limits. It is another shell tab, with the same frame access as the embedded app. The browser anchor, desktop OS opener, and iOS PWA's lack of a popout control are unchanged.

This is a new-document and revalidation rule. It does not revoke old app documents already running across an upgrade. Browser Send and Save to file, and agent diagnostic grants and sends, remain held as described in `docs/temporary-measures.md`. The native crash-loop confirmation is separate. No owner-approval boundary for old live documents is resolved here.

## Alternatives considered

- **Keep local bare app tabs or distinguish them by referrer.** A same-origin tab does not provide a reliable owner boundary. A referrer is not an app identity.
- **Make raw app documents opaque without migrating popouts.** That protects the shell but leaves the ordinary app popout without its SDK bridge.
- **Give apps a second browser origin.** Not adopted in this change. It adds network and pairing setup; the existing shell landing restores the supported app functionality without it.
