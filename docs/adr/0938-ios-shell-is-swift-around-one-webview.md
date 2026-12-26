# 0938: The iOS app is a small Swift shell around one WKWebView

- **Status**: Accepted
- **Date**: 2026-12-25

## Context

The web app learns about the iPhone keyboard after it has moved, from readings
that can be wrong (ADR 0610). iOS also stops a web app's microphone when the app
leaves the screen. A web page cannot fix either one.

## Decision

`ios/` holds a hand-written Swift shell. It loads the server's own web build in
one `WKWebView`. Native code covers keyboard timing, the microphone, the audio
session and the few screens shown before a page exists.

The shell trusts one server, and only one the user scanned, typed or accepted.
All its rules live in `ios/ShellCore`, a Swift package without UIKit, so they
are tested on Linux.

## Rationale

- The web build stays the only client, so every feature still ships once.
- A page can carry a copied `lucidos-build-id` tag, and a redirect can be
  forged. Only the user can say which host is theirs.
- The app updates from Apple and the web build from the user's server. Each side
  must therefore ignore messages it does not know.

## Consequences

- `docs/philosophy.md` now allows native code for the keyboard, microphone and
  audio session, beside push and background work.
- The shell sets `navigator.standalone`, so every web build treats it as an
  installed app.
- Web Push does not work in a `WKWebView`. The installed web app keeps
  notifications until a relay has its own decision.
- Passkeys do not work for a self-hosted name. Permission cards use the session
  code instead.
- UIKit code compiles only on a Mac. Linux checks its syntax and runs the
  `ShellCore` tests (`scripts/ios-check.sh`).

## Alternatives considered

- **Tauri for iOS.** The keyboard, microphone and audio session need Swift there
  too. It adds Rust iOS targets and a split of the desktop crate, and saves
  little.
- **A native client.** Every feature would need a second implementation. That is
  the cost `docs/philosophy.md` rules out.
- **Trusting a server by its build tag.** The tag is public text any site can
  serve.
- **CallKit for calls.** Reports say it takes the microphone away from web
  content.
