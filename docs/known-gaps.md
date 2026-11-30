# Known Gaps

Living registry of **known functional gaps and platform limitations** — things
that don't work (or work only partially) today that a user or developer might
reasonably expect to. Distinct from its neighbours:

- **`docs/temporary-measures.md`** — impermanent code that carries a *concrete
  removal condition*. A gap here may graduate into a temporary measure once
  someone starts closing it.
- **`docs/code-review-priors.md`** — review findings dismissed with evidence.
- **`docs/adr/`** — decisions, including deliberate *no*s.

A gap belongs here when it's a real limitation with no scheduled fix (permanent
platform limits, or work explicitly deferred). Add an entry in the **same change**
that discovers or creates the gap. When a gap is closed, flip its **Status** to
`closed (<date>)`, name the change, and keep the row as history.

Entry shape: **Where · Gap · Why · Status / workaround.**

---

## Pane focus & content-pane iframes

### Tauri native browser (URL preview) does not move the content focus marker
- **Where:** `crates/lucidos-app/src/components/files/UrlPreviewInline.tsx` (Tauri
  branch → native overlay webview via `create_panel_webview` in
  `crates/lucidos-app/src/lib.rs`); the host focus tracker
  `installPaneFocusTracking` in
  `crates/lucidos-app/src/components/layout/paneFocus.ts`.
- **Gap:** Clicking the internal browser in the packaged Tauri desktop app does
  not move the focused-pane marker to `content` — the marker stays on the
  previously focused pane.
- **Why:** The Tauri URL preview is a NATIVE child webview overlaid on the pane,
  not a DOM `<iframe>`. The host-side tracker keys on `window` `blur` +
  `document.activeElement` being a content-pane `<iframe>`; a native webview is
  invisible to both. App iframes and file/HTML/PDF previews ARE DOM iframes, so
  they are covered.
- **Status:** Open — deferred by design decision (2026-07-02, user-approved).
  Closing it needs native focus wiring in `lib.rs` (a child-webview
  focus/pointerdown hook emitting an event the frontend maps to
  `focusedPane = 'content'`), verifiable only in a packaged build (WKWebView can't
  be UI-automated — ADR 0016). Marginal benefit: while the native webview holds OS
  focus the host webview isn't receiving keyboard input, so the host keyboard nav
  the marker drives doesn't apply anyway.

### Host keyboard shortcuts don't work inside a cross-origin URL preview
- **Where:** `crates/lucidos-app/src/components/files/UrlPreviewInline.tsx`
  (browser-mode `<iframe>` branch); `previewIframeShortcuts.ts`.
- **Gap:** While focus is inside a browser-mode URL preview (an external site),
  the shell's keyboard shortcuts (pane focus/hide, narrow/widen, Escape, …) do
  nothing and the chord falls through to the browser's own default.
- **Why:** The preview loads a cross-origin external URL. The keydown bridge
  (`bridgePreviewIframeShortcuts`) needs same-origin `contentDocument` access,
  which cross-origin blocks; and unlike an app, an external page runs no Lucidos
  SDK to postMessage-forward its chords. The PDF preview (same-origin), the HTML
  artifact preview (its own bridge, ADR 0322) and app iframes are all covered.
  The content focus MARKER *does* move (via the
  window-blur tracker) — only the shortcut forwarding is missing.
- **Status:** Open — fundamental cross-origin limitation; no clean fix.

### Many sites refuse to load in the browser-mode URL preview
- **Where:** `crates/lucidos-app/src/components/files/UrlPreviewInline.tsx`
  (non-Tauri iframe branch).
- **Gap:** Opening some URLs in the in-app browser (non-desktop / browser mode)
  shows a blank frame.
- **Why:** Sites that send `X-Frame-Options: DENY`/`SAMEORIGIN` or a CSP
  `frame-ancestors` directive can't be embedded in an iframe. The Tauri desktop
  build sidesteps this with a native webview; the browser build can't.
- **Status:** Open — platform limitation of iframe embedding (the code comment
  already notes "many sites block framing, but it's the best we can do without a
  native webview").

### Window management goes blind while a URL preview is open
- **Where:** `crates/lucidos-app/src/` (`app_window.rs`, `window_persist.rs`,
  `crash_watchdog.rs`, `window_restore.rs`, `panel_preview.rs`).
- **Gap:** With a URL preview open, or merely hidden behind an overlay, five
  window-management paths could not see the window hosting it, which was always
  `main`. The Cmd-Q park left `main` on screen and then went menu-bar-only
  around it. That window had no Dock icon, no Cmd-Tab entry and an unclickable
  menu. The window session recorded itself without `main`, so the next launch
  forgot that window's workspace and frame. File to New Window landed on the
  picker rather than the workspace you were on. The crash watchdog skipped its
  reload, which is the recovery for a previewed page taking the content process
  down.
- **Why:** A preview is a native child webview, and tauri's
  `WebviewWindow`-flavoured lookups answer only for a window whose webviews are
  all itself. Every one of them failed silently: `None`, or a map with the
  window missing. ADR 0140 has the mechanism.
- **Status:** closed in our own crate (2026-08-26), by
  `docs/plans/2026-08-26-a-preview-lives-on-the-window-that-asked-for-it.md`.
  All twelve remaining lookups take the flavour their operation needs, and
  `no_manager_lookup_asks_for_a_webview_window` fails the build on a new one.
  The preview slot is per window too, so a child is hosted on its owner rather
  than parked on `main`. None of it is verifiable outside a packaged build
  (ADR 0016), so the sweep rests on that gate and on reading. One residue
  remains, below.

### A content read that draws no report strands the next one
- **Where:** `crates/lucidos-app/src/panel_preview.rs`, `webview_get_content` and
  `__panel_content_report`.
- **Gap:** two content reads can be in flight from one window, because
  `sendMessage` awaits `getWebviewContent()` outside the per-thread send chain.
  A report carries no request id, so it answers the oldest read waiting. If the
  FIRST read draws no report, the second read's answer is handed to the first.
  The second then waits out its five seconds and its message ships with no page
  content.
- **Why:** the injected JS is guarded on `window.__TAURI_INTERNALS__`, which is
  undefined for a moment after a navigation, so an eval landing there reports
  nothing at all. Pairing by position is right only while reads and reports stay
  one to one.
- **Status:** Open, and older than the per-window preview work. Every read lost
  its content in this case before; now one of the two is answered. Closing it
  means stamping a request id into the injected JS and taking it back as a
  command argument. Arbitrary previewed content invokes that command, and no
  test outside a packaged build can reach it (ADR 0016). A mistake there breaks
  extraction outright, which is worse than the stall it fixes.

### A window hosting a URL preview keeps a stale fullscreen flag
- **Where:** `tauri-plugin-window-state` 2.4.1, `save_window_state` (`src/lib.rs`),
  reached from `crates/lucidos-app/src/window_persist.rs`.
- **Gap:** while a preview is open on a window, that window's `fullscreen` and
  `maximized` stop being refreshed in `.window-state.json`. Its size and
  position stay correct. To see it, enter fullscreen and THEN open a preview on
  that window: the next launch restores it windowed.
- **Why:** the plugin enumerates `webview_windows()` and skips what it cannot
  find, then writes the stale entry anyway. That is the ADR 0140 mechanism
  again, one layer down. Our own gate cannot reach it: a source scan over
  `crates/lucidos-app/src` sees no dependency. The plugin's own `Moved` and
  `Resized` handlers are ungated, which is why only the two flags they do not
  touch go stale.
- **Status:** Open, and NARROWER than before this change. Every preview used to
  be parked on `main`, so `main` was always the skipped window. It is now
  whichever window hosts one, and `main` is the only label stable across
  launches. Closing it upstream is a one-line change (`self.windows()`), which
  is behaviour-preserving for a single-webview app.

### The restore clamp judges the geometry a window had before the placement
- **Where:** `crates/lucidos-app/src/window_restore.rs`,
  `clamp_restored_geometry`; its caller in `app_window.rs` (`reopen_client`,
  after `size_main_window_for_its_workspace`).
- **Gap:** on that path the clamp reads `outer_position` and `inner_size`
  before the placement it is meant to judge has reached the window. A rect that
  needs correcting is passed as healthy. To see it, leave `main` at a saved
  position on a display, unplug that display, and reopen from the tray: the
  clamp runs against the geometry `main` still had.
- **Why:** tao defers both setters to the main dispatch queue
  (`set_content_size_async`, `set_frame_top_left_point_async`), and that queue is
  not drained until the run loop turns. Every caller reads back in the same
  turn.
- **Status:** **Closed**, in three steps.
  - ADR 0178 hands the remembered frame to the builder, which applies it as it
    creates the NSWindow. The clamp reads real geometry on that path.
  - ADR 0193 moved the clamp into `show_startup_window`, which both racers
    reach after the run loop has drained those setters.
  - ADR 0202 removed the read this gap is about. A frame the client CHOOSES
    goes through `window_restore::sanitized_frame`, judged before it is
    written, and the clamp runs only where the client chose nothing. The
    startup show and the reopen share that shape, through
    `app_window::settle_main_geometry`.

### A window too big for the display it sits on is left alone while a bigger one is attached
- **Where:** `crates/lucidos-app/src/window_restore.rs`, `fit_to_displays`; its
  caller `window_desk::watch_desk`. The rule it applies is ADR 0193's, and the
  runtime pass is ADR 0204.
- **Gap:** drag a window sized for a 2560-wide external display onto the
  built-in panel, with the external still plugged in, and it keeps its size.
  Content hangs off the right edge until you drag it back or resize it by hand.
- **Why:** the trigger is "no attached display can hold this window", not "the
  display it is on cannot". The stricter reading catches this case and costs a
  worse one: a window whose big monitor is merely away for the day gets shrunk,
  and the user has to undo that by hand every time. ADR 0193 weighed the pair
  and chose lenient; ADR 0204 kept the same gate at runtime so the two moments
  cannot disagree.
- **Status:** Open by design. The big display is attached and right there, so
  the window can be dragged back onto it. Unplug it and the pass corrects the
  window within about a second.

## Notifications & push

### iOS web push requires an installed (home-screen) PWA
- **Where:** `crates/lucidos-app/src/store/actions/push.ts` (`isIOS() && !isStandalone()` guard), `system-knowhow/notifications/1-conceptual-model.md` §1
- **Gap:** A user browsing Lucidos in an iOS Safari *tab* cannot enable push notifications — the enable flow refuses with "On iOS, add Lucidos to your home screen first to enable push notifications".
- **Why:** iOS Safari only exposes the Service Worker / Web Push APIs to a PWA installed to the home screen (standalone display mode); a plain browser tab has no service worker to subscribe with.
- **Status:** Open — user must "Add to Home Screen" first. Structural iOS/WebKit limitation, no engine-side fix.

### An iOS home-screen app pairs separately from Safari
- **Where:** `crates/lucidos-gateway/src/auth.rs` (`COOKIE_DEVICE_CREDENTIAL`), `crates/lucidos-app/src/components/picker/PairingGate.tsx` (`pairingScreenBranch`), `system-knowhow/remote-access/settings-access.md` § A phone installs before it pairs
- **Gap:** Pairing in an iOS Safari tab does not let the installed home-screen app in. Scanning the Access-page QR with the Camera app always opens Safari, never the app.
- **Why:** iOS gives a home-screen web app its own WebKit storage container. Cookies, localStorage, IndexedDB and the Cache API all live inside it, so nothing web-storage-shaped crosses from Safari. iOS also offers no way to route a scanned link into an installed web app, which is what Android's PWA scope capture does.
- **Status:** Worked around, not closed. Three paths carry a code across. The manifest's `start_url` pairs a fresh install. The shared pasteboard covers an install that already exists. The app's own camera reads the QR. The storage boundary itself is a WebKit platform rule with no engine-side fix.
- **The manifest channel needs the scan to stay on `/~/`.** Only the picker path is public, and only the gateway stamps the code from there into the manifest link an install reads. Two things protect that, and both were once wrong. `index.html`'s cold-start fast path stands down for a `pair` query instead of redirecting to the remembered workspace. And `serve_pairing_shell` stamps a code its caller arrived with instead of dropping it. See `docs/plans/2026-08-21-the-scanned-code-reaches-the-install.md`.
- **Residual:** the code in a `start_url` is fixed at install time. It still expires in five minutes, so a slower install opens with the code refused. A fresh code on the host cannot reach it. The app falls back to Scan or Paste, which is a recovery rather than a fix.

### Web-push banners can't be silently dismissed cross-device on the open web
- **Where:** `system-knowhow/notifications.md` (§ on cross-device dismiss), `crates/lucidos-engine/src/engine/event_bus.rs` `NativePushDismissRequested`
- **Gap:** Reading a notification on one device does not clear the already-delivered banner on the user's other browser/PWA devices. Cross-device dismiss works only for the native macOS desktop app.
- **Why:** Safari revokes a Web Push subscription after 3 *silent* pushes, and Chrome/Firefox show a default "site updated in background" banner on a silent push — so a silent "remove that banner" push is not a usable mechanism on the open web. Only the Tauri desktop app can silently remove a delivered native banner (`removeDeliveredNotifications`).
- **Status:** Open — browser/PWA banners persist until manually swiped. Platform limitation of Web Push.

### Native macOS notifications require a signed `.app` — inert in the dev window
- **Where:** `crates/lucidos-app/src/notifications.rs` (module header + `tauri::is_dev()` early-return)
- **Gap:** Running the desktop app as the dev window (an unbundled build) delivers **no** native macOS banners; only browser/PWA clients get web push during dev.
- **Why:** Apple's supported `UNUserNotificationCenter` API throws for an unbundled binary — `currentNotificationCenter()` requires the process to run inside a signed `.app` bundle. (The deprecated `NSUserNotification` path Apple has dismantled and no longer delivers on recent macOS.)
- **Status:** Open — test native notifications only in a packaged `.app`. Platform requirement.

### The desktop app gets no native notifications off macOS
- **Where:** `crates/lucidos-app/src/notifications.rs` (`#[cfg(not(target_os = "macos"))]` no-ops for `setup`/`show`/`dismiss`/`set_dock_badge`/`set_tray_title`), `system-knowhow/notifications/1-conceptual-model.md` §1/§4
- **Gap:** On a Linux/Windows desktop build the app surfaces no native banners, dock badge, or tray-title unread count.
- **Why:** The embedded WKWebView can't subscribe to Web Push (no service worker), so the engine reaches the desktop app over SSE and renders banners through Apple's macOS-only `UserNotifications` framework — there is no cross-platform native notification path wired. Browser/PWA clients on those platforms still get web push server-side.
- **Status:** Open — only the macOS desktop app has a native path; other desktops rely on a browser/PWA client for notifications.

### iOS PWA push tap forces a full reload, and can fail to deep-link
- **Where:** `system-knowhow/notifications.md` (tenth iteration + the running+icon-launched section), `crates/lucidos-app/public/sw.js`
- **Gap:** Tapping a push notification on an installed iOS PWA always performs a full cross-document page reload; and when the PWA is already running *and* was last launched from its home-screen icon, the tap can fail to navigate to the notification's target (it just focuses).
- **Why:** WebKit implements neither `launchQueue`/`launch_handler: focus-existing` nor a same-document declarative navigate to an already-open window, so a cross-document query-string URL (a full reload) is the only channel. The running+icon-launched failure is a documented upstream iOS WebKit bug where `notificationclick` never fires — no reliable client-side cure.
- **Status:** Open — upstream WebKit limitation; the reload *is* the navigation, and the deep-link edge case has no client-side fix.

## Packaged vs dev

### Gateway self-reload control is dev-only
- **Where:** `docs/dev-runtime.md` § "Gateway self-reload"; gateway control status `packaged` field (`crates/lucidos-gateway/src/`), `crates/lucidos-app/src/desktop.rs` (`LUCIDOS_PACKAGED=1`), `crates/lucidos-app/src/components/.../WorkspacePicker.tsx`
- **Gap:** The workspace picker's "reload the gateway onto the rebuilt binary" control (`POST /~/api/v1/control/gateway/reload`, re-exec in place) is hidden in packaged builds.
- **Why:** In-place re-exec onto a rebuilt on-disk binary only makes sense in dev (a CC Apply rebuilds the gateway under a running gateway). A packaged build never rebuilds in place — its updates go through the app updater + a full launchd service restart.
- **Status:** Open by design — packaged gateway updates are delivered by the updater, not an in-place reload.

### Frontend-only in-process Apply refresh is dev-only
- **Where:** `crates/lucidos-engine/src/engine/frontend_refresh.rs` (`refresh_served_frontend_after_rebuild`), `crates/lucidos-engine-boot/src/frontend_tasks.rs` (peer `spawn_served_frontend_sync`), `.claude/rules/dev-runtime.md` § "Exception: a frontend-only Apply…" and § "Shared build-watch"
- **Gap:** The fast path where a pure frontend change advances the served client without an engine restart exists only in dev — both for the applying workspace (in-process re-snapshot on Apply) and for **peer** workspaces (a ~10s periodic re-snapshot of the checkout-shared `dist/` when INV-A-safe, emitting `ServedFrontendAdvanced`); packaged Applies don't get an in-process client swap.
- **Why:** In dev the engine serves a pinned snapshot of a live `dist/` and can re-snapshot in place. Packaged serves an immutable bundled Resources directory that is already one unit — there is no live `dist/` to re-snapshot, so the refresh is a no-op there. (Packaged is also single-workspace-per-install, so the cross-workspace peer case doesn't arise.)
- **Status:** Open by design — packaged frontend updates ship via the updater's full restart. The cross-workspace peer propagation gap (a peer serving a stale client with no badge) is **closed in dev** by the periodic sync — see `docs/plans/2026-07-03-cross-workspace-frontend-only-refresh.md`.

### No HMR anywhere; no Vite in the serving path
- **Where:** `crates/lucidos-app/src/main.tsx` (`import.meta.hot` path inert under built serving), `.claude/rules/dev-runtime.md` § "Frontend: the engine serves the built `dist/`", ADR 0014
- **Gap:** There is no hot-module-replacement in the running app; a code change is picked up by a full browser refresh after the build-watch republishes `dist/`.
- **Why:** ADR 0014 removed the live Vite dev server from the serving path — the engine serves the built `dist/` directly. The build-watch runs a fresh `vite build` per change instead of incremental HMR; the old `import.meta.hot` path is inert under built serving.
- **Status:** Open by design — reload to pick up a change (rebuild is typically sub-second).

### The default `curl | sh` installer 404s today
- **Where:** `install.sh` (download-and-run default), `.github/workflows/release-tarballs.yml` (the attach step), `.claude/rules/build-release.md` § Installer
- **Gap:** The default installer path downloads `lucidos-<version>-<triple>.tar.gz` from GitHub Releases, but no release asset was published, so the download returned 404.
- **Why:** The release workflow uploaded tarballs as **workflow artifacts only** and never auto-attached them; attaching to a Release was behind a manual `workflow_dispatch` + tag ref + opt-in flag.
- **Status:** **Closed (2026-07-30)**, and its residual closed too (2026-08-04). Attaching became automatic on 2026-07-30 and every release from v0.16.0 on carries all four per-platform tarballs + `.sha256` sidecars, but the attach landed 11 to 35 minutes AFTER the Release was cut, so a download started inside that window still 404s (v0.21.0: published 15:49:28Z, Intel Mac tarball attached 16:24:14Z). That window is gone: the tag push is now what attaches, the Release is created as a DRAFT and published only once all four are on it, so a release is complete at the moment it becomes public. `download_failed` still offers `--version <older>` / `--dev` / `--from-tarball` for the other causes.

### Linux / cross-arch releases come only from the CI matrix
- **Where:** `scripts/build-headless.sh` (native-only; `--triple` must equal the host), `.github/workflows/release-tarballs.yml` (per-arch runners, `ubuntu:22.04` container, "Assert portability floor")
- **Gap:** You cannot locally produce a Linux (or cross-architecture) release tarball for a triple other than the build host's, and the resulting binaries won't start on distros older than the glibc 2.35 floor (pre Ubuntu 22.04 / Debian 12 / RHEL 9).
- **Why:** `build-headless.sh` compiles natively (relocatable Postgres + pgvector are fetched/compiled per platform), so cross-arch artifacts must come from CI's per-arch native runners; the Linux entries build inside `ubuntu:22.04` to pin the glibc floor, and a symbol above it fails the build.
- **Status:** Open — it constrains the *build*, not the install: CI attaches all four triples to every published Release, so a non-host Linux/arch user installs normally. What you cannot do is produce that tarball locally for another triple; on an older-glibc distro use `--dev` (build from source on the target), since the prebuilt tarballs don't support it.

### A directly-launched engine can inherit another workspace's gateway identity
- **Where:** `scripts/lib/workspace.sh` (`start_engine`, the direct-front launch used by `web-dev.sh` / `tauri-dev.sh` / the e2e harness), against the three vars only `crates/lucidos-gateway/src/stack.rs` is supposed to set: `LUCIDOS_WORKSPACE_ID`, `LUCIDOS_GATEWAY_PORT`, `LUCIDOS_API_PORT`.
- **Gap:** `start_engine` spawns the engine with the ambient environment, so an engine launched from a shell that already carries those vars adopts a foreign workspace's identity. A coding-agent session is exactly such a shell: the engine that spawned it exports its own, so `./scripts/e2e-api.sh` run from inside one launches the `e2e-test` engine believing it is `dev`. Observed 2026-08-10, when the `e2e-test` engine reported the `dev` workspace's display label.
- **Why:** `crates/lucidos-engine/src/api/base_path.rs` documents these as "set by the gateway when it spawns this engine", and the gateway does write all three from one registry row. Nothing enforces that on the direct-launch path, which predates the gateway and passes the environment through untouched.
- **Status:** Closed for the e2e harness, open for the other direct launchers. The harness sets both variables from a gateway that lists the e2e workspace at the engine's port, or clears both (`scripts/lib/e2e_gateway.sh`, ADR 0385). A `LUCIDOS_NO_GATEWAY` launch of `web-dev.sh` or `tauri-dev.sh`, and a bare `cargo run`, still pass the environment through.
  - **Label:** `GET /api/v1/workspace-label` accepts a registry row only when its `port` is also this engine's port (`api/workspace_label.rs`). `swap_ports` rewrites the port per workspace and leaves an inherited slug alone, so a leak splits the pair. A launch that rewrites neither still matches both halves.
  - **Unguarded:** `api::history::restart_via_gateway` would restart the workspace the inherited slug names. `boot_report` and `boot_failure` would file phases under it.
  - **The fix for the rest:** the launcher sets the variables to the truth for the workspace it starts. Clearing them would strip the metas from a workspace the gateway later adopts.

## Testing & automation

### The packaged macOS app's WKWebView UI can't be automated
- **Where:** `docs/adr/0016-packaged-tauri-e2e-boot-smoke-test.md`, `scripts/e2e-packaged.sh`, `docs/e2e-test-decisions.md`
- **Gap:** There is no end-to-end UI test that drives the *actual packaged macOS window* — panel webviews, native menus, tray, notification taps. `e2e-packaged.sh` asserts only the headless boot chain (service role, embedded Postgres, gateway/engine health, static serving).
- **Why:** Apple's WKWebView exposes no WebDriver, and `tauri-driver` supports only Linux/Windows — there is no supported way to drive the packaged window in CI on macOS.
- **Status:** Open — the packaged window's UI is covered only by the boot smoke test + unit tests of the non-UI Tauri logic; the in-window UI is manually verified.

### The packaged smoke test is opt-in, heavy, and macOS-only
- **Where:** `scripts/e2e-packaged.sh` (Darwin-only `SKIP` guard), `scripts/e2e.sh` (`--packaged` / `LUCIDOS_E2E_PACKAGED=1`), `docs/e2e-test-decisions.md`
- **Gap:** The packaged build smoke test does not run in the default `./scripts/e2e.sh` suite, and skips entirely (exit 0) on non-macOS — so a Linux CI run never exercises a packaged boot chain.
- **Why:** Building the `.app` is a full release engine+gateway build + a relocatable Postgres download + a frontend build + `cargo tauri build` — too heavy for every run; and the `.app` + embedded Postgres bundle is macOS-first.
- **Status:** Open by design — the nightly opts in via `--packaged`; there is no packaged-runtime smoke test for Linux.

### Real-embedder tests are feature-gated and skip on network outage
- **Where:** `.claude/rules/testing.md` § Real-Embedder Tests, `scripts/e2e-embedder.sh`, `crates/lucidos-engine/src/memory/fastembed.rs` (`is_model_fetch_failure`)
- **Gap:** Tests that exercise the real embedding model's semantic behaviour (cross-lingual similarity, Norwegian synonyms, ranking) don't run under a plain `cargo test`, and can silently skip.
- **Why:** They sit behind the `real-embedder-tests` Cargo feature and download ~465 MB from huggingface.co on a cold cache; to stay resilient to HF outages, a cold cache + unreachable HF degrades the test to *skipped* (returns `None`) rather than failing.
- **Status:** Open by design — run `./scripts/e2e-embedder.sh` to exercise them; a cold-cache offline run skips rather than covers.

### The mobile-webkit navigation wedge is mitigated, not eliminated
- **Where:** `docs/e2e-test-decisions.md` § "mobile-webkit navigation wedge" (Variant 2), `scripts/lib/webkit_reaper.sh`, `crates/lucidos-app/playwright.config.ts`
- **Gap:** A residual WebContent cold-start stall can still hang a `mobile-webkit` (iOS Safari emulation) e2e page under heavy host contention.
- **Why:** Variant 2 is intermittent and load-dependent and only reliably clears on a fresh browser context (the whole-test `retries: 1`); the RSS reaper is a safety net against host memory exhaustion, not a cure for the wedge itself.
- **Status:** Open — mitigated via preflight health check, retry, and reaper; not deterministically fixed (browser-side).

### `bash_background` unit tests are load-sensitive and flake under host contention
- **Where:** `crates/lucidos-engine/src/engine/bash_background.rs` `#[cfg(test)] mod tests` — notably `killed_task_preserves_output_written_before_kill` (:547), `drain_returns_only_new_output_each_call` (:446), `wait_zero_matches_legacy_non_blocking_drain` (:870).
- **Gap:** These spawn real subprocesses and poll for their output within fixed windows (e.g. "task did not finish within 8s after kill"). On a saturated host they intermittently fail with `first stdout: ""` / `stdout: ""` / the 8s timeout, and *which* test fails varies per run. Observed 2026-07-26 while the machine was running continuous cargo + vite builds: 1 failure in a full-suite run, then across three consecutive module-only runs — ok, 2 failures (a different pair), ok. The same test passes reliably when run alone.
- **Why:** The assertions are wall-clock races against real process scheduling, not logic. Under contention the child simply hasn't been scheduled to write before the deadline. Making them deterministic means restructuring around a readiness signal rather than a sleep/poll window — a change to the tested module's test harness, not to any caller.
- **Status:** Open — unrelated to any feature work that trips it, so don't chase it from an unrelated diff. Re-run the module (or the single test) to confirm a failure is this flake before treating it as a regression; a genuine regression fails deterministically and names the same test every time.

### `git_cmd_await_lock_file_does_not_retry_a_real_failure` flakes under host load
- **Where:** `crates/lucidos-engine/src/engine/git_ops_tests/merge.rs` (the ceiling assertion at the end of the test).
- **Gap:** The test proves a non-lock git failure returns on the first attempt rather than burning the retry budget. It does that with a wall clock, so under contention it intermittently fails by a small margin. Observed at 860.40ms against an 840.95ms ceiling on a full-suite run that took 166s, where the same run usually takes 100s. It passed immediately on a re-run of the module alone.
- **Why:** The ceiling is already calibrated per host, as `one_fork * 2 + LOCK_FILE_RETRIES * LOCK_FILE_BACKOFF / 2`, after a flat 500ms bound proved to be measuring fork latency. Calibration still times the control fork and the measured fork at two different moments, so load between them lands directly in the margin. The test's own comment concedes the limit: fork jitter on a loaded host is larger than one backoff, so no wall-clock bound separates one stray retry from none.
- **Status:** Open, same class as the `bash_background` row above. Re-run the module alone before treating a failure here as a regression; a real one fails deterministically. Closing it means asserting the retry COUNT rather than elapsed time, which needs a seam in `git_cmd_await_lock_file` that does not exist today.

### The API e2e apply tests race the suite's other tree writers
- **Where:** `crates/lucidos-e2e/tests/api_support/changes_test.rs` (`sequential_apply_two_changes_succeeds`), `app_coding_agent_test.rs` (`app_coding_agent_concurrent_apply`), against the `workspace_tree_lock()` contract in `api_support/mod.rs`.
- **Gap:** Both apply tests merge a branch into the e2e workspace's repo, and a merge refuses a dirty tree. Several other tests in the same parallel run legitimately create and delete non-ignored files there (the trigger tests' script files, the CLI data-write test, the app-seeding helper), so an apply that lands inside one of those windows fails with `Cannot merge: the repository has uncommitted changes`. Observed 2026-08-10: both failed together on one run and both passed on an immediate re-run of the identical tree.
- **Why:** `workspace_tree_lock()` exists for exactly this hazard but is currently written for one reader, the whole-tree snapshot test, which takes `write()` while the writers take `read()`. The apply tests need the same exclusion for the same reason (they too depend on the tree being still) and do not take it, so nothing serialises them against the writers.
- **Status:** Open. The fix is to have the two apply tests take a guard the writers already respect, which means promoting them to `write()` holders of the same lock. Until then, treat a `Cannot merge: ... uncommitted changes` failure in either test as this race and re-run before chasing it; a real regression reproduces.

## Mobile vs desktop

### Keyboard input features are desktop-only no-ops on mobile
- **Where:** `crates/lucidos-app/src/store/actions/pane.ts` (`toggleMaximizeFocusedPaneGroup`, `focusOrToggleThreadDrawer`, `stepThreadPaneWidth`/`stepThreadDrawerWidth`/`resetPaneLayout` — all `if (isMobile()) return;`), `crates/lucidos-app/src/hooks/useKeyboardShortcuts.ts` (`shouldTypeToFocusPrompt` false on mobile)
- **Gap:** Pane maximize (⌘⇧↵), drawer focus (⌘⇧1), pane narrow/widen/reset, and type-anywhere-to-focus-the-prompt do nothing on mobile.
- **Why:** Mobile navigates panes by swipe and has no `focusedPane` signal, no split divider to resize, and its on-screen keyboard / IME composition is incompatible with type-to-focus.
- **Status:** Open by design — these are desktop-only interactions with no mobile equivalent.

### `data-tooltip` tooltips are desktop-only
- **Where:** `.claude/rules/frontend.md` ("No native tooltips: Use `data-tooltip`. Desktop-only.")
- **Gap:** Buttons/icons that carry `data-tooltip` reveal no hint on touch devices.
- **Why:** The tooltip system is hover-driven; touch devices have no hover state, and there is no universal longpress-tooltip fallback.
- **Status:** Open — mobile users don't get tooltip text; important affordances need a visible label instead.

### A mouse hold on the call control swallows one later keyboard activation
- **Where:** `crates/lucidos-app/src/hooks/useLongPress.ts`, opened by `components/chat/CallToggle.tsx`, whose menu lists `MicrophoneList`
- **Gap:** Hold the call control with a MOUSE to open the microphone picker, then activate that same control with the keyboard. The first Enter does nothing; the second works. Any pointer press on it clears the state.
- **Why:** The picker's overlay makes the shell behind it inert, and it names no anchor. A gesture-opened overlay must not, or one tap would both dismiss the menu and place a call. A mouse has no implicit pointer capture, so the release hit-tests elsewhere. `onPointerUp` then never runs, and the fuse bounding the click-swallow is never armed. Touch is unaffected: implicit capture delivers the release.
- **Status:** Open. Two fixes were tried and both were worse. Arming the fuse at fire time cuts a long hold's own swallow short, which would let a drawer-row hold also focus the thread. `setPointerCapture` retargets the paired `click`, so a press dragged off a control and released would fire its action. It also suppresses the boundary events `onPointerLeave` cancels on.

### The thread drawer overlay is desktop-only
- **Where:** `crates/lucidos-app/src/components/drawer/ThreadDrawer.tsx` ("The drawer overlay (threadDrawerOpen) is desktop-only")
- **Gap:** The overlay thread drawer (browse/keyboard-nav threads while viewing one) does not exist on mobile.
- **Why:** On mobile, threads are a separate swipe-navigated pane rather than an overlay on the thread pane — a fundamentally different layout.
- **Status:** Open by design — mobile thread navigation is pane-based.

## Offline / PWA / service worker

### The live event stream isn't served by the service worker
- **Where:** `crates/lucidos-app/public/sw.js` (SSE bypass — "intercepting it hangs the worker — let the browser handle it natively")
- **Gap:** Real-time updates (new messages, status changes) require an online connection; nothing is delivered offline.
- **Why:** The SSE stream (`/api/v1/events`) is deliberately not intercepted — keeping the SW alive for the whole streaming connection hangs the worker when two SW versions coexist during an update.
- **Status:** Open by design — SSE is online-only; the UI reconnects when back online.

### App-UI iframes aren't cached — apps can't open offline
- **Where:** `crates/lucidos-app/public/sw.js` ("app-UI iframes (`/app/<id>/`) … are NOT the SPA shell — they must reach their own server-rendered HTML")
- **Gap:** Opening an app while offline fails; the iframe can't load its engine-rendered HTML.
- **Why:** The SW's network-first shell cache is scoped to exactly `/` to avoid poisoning the shell URL with stale app HTML, so app-UI navigations must reach their own server fresh and are not cached.
- **Status:** Open — apps require network to open.

### Non-GET requests aren't SW-intercepted; iOS body cloning is unreliable
- **Where:** `crates/lucidos-app/public/sw.js` (GET-only interception; iOS WebKit body-stream cloning note — large bodies reject with "TypeError: Load failed")
- **Gap:** Mutations (POST/PUT/PATCH/DELETE — send message, upload image, etc.) get no service-worker retry/offline handling, and large-body mutations can fail outright on iOS.
- **Why:** iOS WebKit can't reliably clone a request body when `respondWith` re-issues the request, so the SW leaves mutations to the network directly.
- **Status:** Open — mutations need a live connection; large uploads on iOS depend on WebKit's own handling.

### Cold offline boot depends on a prior online session
- **Where:** `crates/lucidos-app/public/sw.js` (`networkFirstShell` — "the cache is the offline fallback only")
- **Gap:** A first-ever cold start with no network cannot boot the app.
- **Why:** The navigation shell (`index.html`) is served network-first so it always matches the server's current `/assets/*` bundles; the cache is only an offline fallback populated by a prior successful online load.
- **Status:** Open by design — offline start requires a previously-cached session (chosen over a stale-shell black-screen failure mode).

## App iframes & JS SDK

### App-iframe keyboard chords can't suppress the browser default
- **Where:** `.claude/rules/frontend.md` (SDK keyboard forwarding — "that path can't suppress the browser default (it has no synchronous event to cancel)"), `packages/lucidos-sdk/src/keyboardForward.ts`
- **Gap:** A host shortcut chord pressed while focus is inside an *app* iframe still triggers the browser's own default for that combo (e.g. a context menu), even though the Lucidos action also runs.
- **Why:** An app iframe forwards chords up over `postMessage`, which is asynchronous. By the time the host receives a chord, there is no live event to `preventDefault()`. So the browser default can't be cancelled. (The same-origin PDF preview is bridged directly. The HTML artifact preview has the host's bindings stamped into its frame, which matches them synchronously. Both can cancel it; apps can't.)
- **Status:** **Closed (2026-09-29)** by `docs/plans/2026-09-29-familiar-keyboard-shortcuts.md`. The host pushes its current bindings to each app frame on the `keybindings` channel (`store/actions/app-keybindings.ts`), on load and on every rebind. The SDK matches a keydown against them synchronously and cancels the browser default, so ⌘P opens file search and not the print dialog. One residual: a chord pressed before the frame's `load` push lands still reaches the browser.

### Screenshot capture fails on modern CSS colours → DOM-only
- **Where:** `packages/lucidos-sdk/src/capture.ts` (html2canvas throws on `color()`/`oklab()`/`oklch()`/`color-mix()`; degrades to a DOM snapshot)
- **Gap:** An app that uses CSS Color 4 functions (common in modern design tokens) gets no rasterized screenshot from `lucidos._capture()` — only a text DOM snapshot reaches the agent.
- **Why:** html2canvas predates CSS Color 4 and throws on those functions; capture is best-effort and falls back to a geometry+classes DOM walk that can't fail on colours it can't parse.
- **Status:** **Closed (2026-10-08)** by `docs/plans/2026-10-08-app-capture-without-an-iframe.md`. html2canvas is gone. The SDK draws the page through an SVG `foreignObject`, so the browser paints every colour function itself.

### App toasts can't carry action-button callbacks
- **Where:** `packages/lucidos-sdk/src/ui.ts` (`toast` — "The host's action-button callbacks can't cross the postMessage boundary")
- **Gap:** `lucidos.ui.toast()` from an app can only show a message + severity + basic options — no clickable action buttons like the host's own toasts.
- **Why:** Callback functions aren't serializable across the iframe `postMessage` boundary; only plain data crosses.
- **Status:** Open — apps get message-only toasts.

## LLM providers & models

### Vertex ADC: only `authorized_user` credentials work in-engine
- **Where:** `crates/lucidos-core/src/llm/vertex/adc.rs` (module header), CLAUDE.md § Environment Variables (other types "fall back to the `gcloud` subprocess (dev only)")
- **Gap:** Vertex authentication with `service_account`, `external_account`, or `impersonated_service_account` ADC credential types doesn't work in a packaged/headless engine.
- **Why:** Only the `authorized_user` ADC type is parsed and refreshed in-engine; other types return `None` and require falling back to the `gcloud` CLI subprocess, which a packaged build doesn't ship.
- **Status:** Open — packaged/headless Vertex needs an `authorized_user` ADC (`gcloud auth application-default login`); other types are dev-only via the `gcloud` binary.

### Responses-API models drop image content
- **Where:** `crates/lucidos-core/src/llm/openai/responses.rs` (`ContentBlock::Image { .. } =>` "Responses API (codex models) doesn't support images — skip")
- **Gap:** Sending an image to a model that uses OpenAI's Responses API (GPT-5+ / Codex) silently omits the image.
- **Why:** The Responses API wire format the engine emits has no image support, so image blocks are skipped when building the request.
- **Status:** **Closed (2026-10-17)** by "fix(llm): the Responses API sends images as input_image parts". The builder sends each image as an `input_image` data URL part, in block order. A tool's image follows its function call output, and a cache-marked message keeps its images too. The wire no longer decides which models see images.

### OpenRouter and local providers are Chat-Completions-only, with no routing heuristic
- **Where:** `crates/lucidos-core/src/llm/openai/mod.rs` (`force_chat_completions` for OpenRouter/local), `crates/lucidos-core/src/llm/model_registry.rs` ("no rule for these shapes, so it falls back to Vertex (documented limitation)")
- **Gap:** A GPT-5+/Codex-class model served via OpenRouter or a local OpenAI-compatible server is pinned to the Chat Completions API (never the Responses API); and if such a model id is missing from the `models` table, provider routing falls back to Vertex rather than the intended backend.
- **Why:** OpenRouter/local backends implement only Chat Completions, so `force_chat_completions` is set; and the prefix routing heuristic recognizes only `gpt-`/`claude-` shapes — OpenRouter (`z-ai/*`) and local ids have no prefix rule, so an exact registry hit is required.
- **Status:** Open — keep OpenRouter/local models present in the registry; Responses-API-only features are unavailable through them.

### Only two embedding models are supported
- **Where:** `crates/lucidos-engine/src/memory/fastembed.rs` (`resolve_model` errors on anything but `bge-small-en-v1.5` / `multilingual-e5-small`)
- **Gap:** `LUCIDOS_EMBEDDING_MODEL` accepts only those two 384-dim models; any other id is rejected at startup.
- **Why:** The resolver hardcodes the two supported models (schema/backfill assume 384-dim vectors).
- **Status:** Open — no alternate embedding model without code + a migration for the vector dimension.

### Memory created during the model-load window isn't auto-indexed
- **Where:** `crates/lucidos-engine/src/engine/memory/extract.rs` (`index_memory_inner_impl` skips when `!self.embedder.is_ready()`), `crates/lucidos-engine/src/engine/memory/embedder_retry.rs` (post-install `reembed_stale`)
- **Gap:** The embedding model loads in the background so boot is never blocked (see `memory::EmbedderSlot`); chat messages / artifacts created before it lands are not extracted into memory, and are not indexed automatically once it does.
- **Why:** Indexing requires an embedding, which errors `EMBEDDER_UNAVAILABLE` while the slot is empty. The post-install `reembed_stale` sweep only re-embeds *existing* `memory_entries` rows (stale model id) — it can't create rows for items that never inserted one. On a warm cache the window is a few seconds (extraction runs post-response, so the model is almost always ready in time); on a cold cache it lasts the ~465 MB download.
- **Status:** Open — a manual memory rebuild **run once memory is active** recovers boot-window items (a rebuild is refused while the model is still loading, since it clears entries before re-indexing — see `rebuild_memory`); a durable replay queue was out of scope for the boot-unblock change (`docs/plans/2026-07-07-background-embedding-model-load.md`).

## Coding agents

### A coding-agent thread's backend is locked at first session
- **Where:** `crates/lucidos-agents-api/src/api/chat.rs` (`validate_thread_continuity` → `StatusCode::CONFLICT`), `docs/adr/0004-codex-as-second-coding-agent.md`
- **Gap:** Claude Code, Codex and Pi are fixed for the life of a session. A follow-up requesting a different backend receives HTTP 409.
- **Why:** The backend is chosen at first send and locked. Each backend resumes only its own sessions, so a mid-thread flip would silently lose the conversation context.
- **Status:** Open by design. Start a new thread to use another backend.

### The Codex `exec` protocol lacks cards, streaming, and graceful interrupt
- **Where:** `crates/lucidos-agent-codex/src/codex.rs` (module header), `docs/adr/0005-codex-app-server-protocol.md`, `crates/lucidos-agents-api/src/engine/agent_session/run_session/run.rs` (`INTERRUPT_ESCALATE_AFTER`)
- **Gap:** Running Codex under `LUCIDOS_CODEX_PROTOCOL=exec` (the escape hatch) gives no permission cards (sandbox escalations fail instead of asking), no per-token streaming (items arrive whole), and no graceful interrupt (cancel kills the child, losing partial work).
- **Why:** `codex exec` runs exactly one turn per process with no protocol for permission requests or a graceful wind-down; the OS sandbox is the only guard. It's kept wired only as a rollback lever because the app-server protocol is upstream-experimental. (Even app-server's graceful `turn/interrupt` hard-kills after an 8s escalation.)
- **Status:** Open by design — default `app-server` protocol carries these; `exec` is a deliberately reduced fallback.

### Cross-workspace coding-agent spawns can't be child threads
- **Where:** `crates/lucidos-core/src/llm/tools/threads.rs` (`run_coding_agent` — "child-thread auto-resume callbacks across workspaces are unsupported; the tool refuses child + cross-workspace with an error")
- **Gap:** Spawning a coding agent into a *different* workspace must be `relation="top"`; you can't get the automatic callback-resume of a child thread across workspaces.
- **Why:** The auto-resume callback that a child thread relies on isn't wired to cross a workspace boundary.
- **Status:** Open — cross-workspace work runs as an independent top-level thread; sequential dependencies need manual follow-up.

### `run_coding_agent` can't target unregistered or non-git folders
- **Where:** `crates/lucidos-core/src/llm/tools/threads.rs` (`run_coding_agent` description — unregistered git folder / non-git directory "not supported in v1; refused with a clear error")
- **Gap:** You can't point a coding-agent session at an arbitrary directory — only Lucidos itself, an installed app's `data/apps/<id>/`, or a registered external repo.
- **Why:** v1 resolves targets via the repo registry / app layout; an unregistered or non-git path is refused rather than silently handled.
- **Status:** Open — register the repo first (`manage_repositories action='add'`), or use the chat file tools for `data/` subtrees.

### A rung pick under the Successor card can later switch the thread without asking
- **Where:** `crates/lucidos-app/src/components/chat/useRungState.ts` (`cardPickRidesSend`, `cardPickSendProceeds`, the card branch of `pickModelSelection`), `crates/lucidos-app/src/components/chat/SuccessorCard.tsx`
- **Gap:** A pick made under the Successor card aims the successor, but it lands in the same pending pair any send in this thread carries. The send check asks the rung switch question only while the card shows. After *Stay here*, or once the card goes cold, the next send switches the thread and rebuilds its cache with no question. The check also ignores a thread that runs the default implementer's model, so an effort-only pick there never asks.
- **Why:** One rung control serves two targets: the successor and the current thread. Each guard patches one path through that shared state, and the edge cases keep multiplying.
- **Status:** Resolved. A card pick now lives in its own `successorCardPick` signal, never in a pair a send carries, and the card drops it when it closes. A send while the card holds it asks first, and *Switch* records it on the engine. The redesign still stands as the cleaner shape: the successor's model is chosen in one place on the card, and the prompt box's rung control only ever applies to the current thread.

### A failed warm Continue leaves its successor request open
- **Where:** `crates/lucidos-agents-api/src/api/threads/successor.rs` (`request_narrative`), `crates/lucidos-agents-api/src/engine/successor.rs` (`pending_successor_request`)
- **Gap:** A warm Continue records `SuccessorRequested` before it submits the handoff request. The submit can fail, for example when the thread turned busy. The UI then reports a failure, but the event stays open until the thread next idles. An agent handoff in that window picks up the message and implementer of the failed Continue.
- **Why:** Recording and submitting are two steps with no rollback, and no event withdraws a request.
- **Status:** Open, deferred to the same Successor card redesign as the gap above.

### Pi runs only where the workspace's Vertex provider serves Gemini 4
- **Where:** `crates/lucidos-engine/src/engine/pi_install/managed.rs` (`provider_available`, `usable`), `crates/lucidos-core/src/llm/pi_menu_options.json`, `crates/lucidos-agents-api/src/api/pi_model_route/`, `docs/adr/0836-github-copilot-provider-and-universal-pi-model-route.md`
- **Gap:** Pi previously offered only three Gemini 4 models routed exclusively through Vertex, locking out workspaces without Vertex ("Pi needs Vertex").
- **Why:** Pi's original model route only spoke the Vertex wire protocol.
- **Status:** Resolved (ADR 0836). Pi's loopback model route now serves four native wire families (`vertex`, `anthropic`, `openai-responses`, `openai-completions`) through `model_registry::resolve_route`. Pi unlocks whenever any configured provider serves a Pi model (`provider-missing` replaces `vertex-missing`).

### Pi gets no cache keep-alive
- **Where:** `crates/lucidos-engine/src/engine/event_wait/keep_alive.rs` (`status`, `Agent::Pi`), `crates/lucidos-core/src/engine/thread_events/keep_alive_status.rs` (`CacheKeepAliveNotKeptReason::Pi`)
- **Gap:** A waiting Pi thread is never pinged. Its keep-alive status is `not_kept` with reason `pi`, whatever `cache_keep_alive_mode` says.
- **Why:** The keep-alive pings a Claude Code session or a Lucidos Agent thread. It has no ping for a pi process, as it has none for Codex.
- **Status:** Open, deferred.

### Pi has no sub-agents
- **Where:** `crates/lucidos-core/src/core/pi_tools.rs` (`PiTool`), `crates/lucidos-agents-api/src/engine/agent_session/prompts.rs` (`PI_TOOLS_RULE`)
- **Gap:** A Pi session cannot hand work to a sub-agent, so a Pi thread never shows a *sub-agent step*. It has no web search tool either.
- **Why:** The gate allows `bash`, `edit`, `write`, `read` and the question tool. It refuses any other tool name.
- **Status:** Open, deferred. A new tool needs a `PiTool` row first.

### A repository's Claude Code hooks do not run under Pi
- **Where:** `crates/lucidos-runtime/src/runtime/pi_profile.rs` (`LOCKDOWN_ARGS`), `crates/lucidos-cli/src/pi_gate.rs`, `docs/adr/0831-pi-as-third-coding-agent.md`
- **Gap:** A hook a repository configures for Claude Code never runs in a Pi session. In this repository that covers the write-time prose and em-dash hooks.
- **Why:** Hooks are a Claude Code mechanism. For Pi, the gate runs the plan gate, the guard on a `kill` in a shell command and the permission core.
- **Status:** Open by design. The review-time check scripts cover what a write-time hook would have caught.

### Old managed pi releases stay on disk until Pi is removed
- **Where:** `crates/lucidos-engine/src/engine/pi_install/mod.rs` (`install`, `remove`)
- **Gap:** Each pin move unpacks one more tree under `~/.lucidos/pi/releases/` and repoints `current`. Nothing deletes an earlier tree until the owner removes Pi in Settings.
- **Why:** A pi process keeps running from the tree it started in, so an update deletes none.
- **Status:** Open. Remove Pi in Settings → Coding Agents and install it again to reclaim the space.

### Stop does not interrupt a pi update that a turn started
- **Where:** `crates/lucidos-engine/src/engine/pi_install/managed.rs` (`ensure_pinned_before_turn`), `crates/lucidos-runtime/src/runtime/pi.rs` (`PiRuntime::spawn`), `crates/lucidos-agents-api/src/engine/agent_session/run_session/run.rs`
- **Gap:** The first Pi turn after a pin move downloads the pinned pi before its session starts. A Stop during that download takes effect only when the download ends.
- **Why:** `ensure_pinned_before_turn` takes no cancel token. The session reads its startup cancel again only after the spawn returns.
- **Status:** Open. The wait is one archive download.

### Removing Pi does not wait for running Pi sessions
- **Where:** `crates/lucidos-agents-api/src/api/pi_install.rs` (`remove_at`), `crates/lucidos-engine/src/engine/pi_install/managed.rs` (`remove`)
- **Gap:** Remove in Settings deletes every managed pi tree and every Pi profile at once. It does not look for a running Pi session, so a session can lose its files in the middle of a turn.
- **Why:** `remove` takes only the install's own locks. Nothing ties a running session to the tree it runs from.
- **Status:** Open. Stop the running Pi threads before you remove Pi.

## Backup & restore

### Restore is picker-only and local-`.enc`-only
- **Where:** `docs/adr/0015-restore-in-the-workspace-picker.md`, `system-knowhow/backups.md` ("Restore is **not** an engine operation")
- **Gap:** A user/agent can't restore a backup through the engine or a chat action, and can't restore directly from a cloud provider — restore happens only from the workspace picker, from a local encrypted `.enc` file.
- **Why:** The engine is stateless and the gateway (which drives restore) has no per-workspace OAuth (provider tokens live in the workspace's Postgres), so a local file sidesteps cloud auth; restore requires provisioning a fresh workspace, a launcher/gateway responsibility.
- **Status:** Open — download the `.enc` from your provider and restore it via the picker; Settings keeps backup *creation* only.

### Restore drops the archive's `~/.lucidos` user-global content
- **Where:** `docs/adr/0015-restore-in-the-workspace-picker.md` ("Given up (for now): … restoring the archive's `~/.lucidos` content"; `restore_archive_into` drops `user_dir/`)
- **Gap:** Restoring a backup recovers the workspace directory + database but not machine-global content captured in the archive (user-global knowhow, cache, gateway registry).
- **Why:** Restoring `user_dir/` would clobber machine-global state such as the gateway's `workspaces.json`, risking data loss; selective restore was deemed too ambiguous/risky for now.
- **Status:** Open — only workspace dir + DB are restored; `~/.lucidos` is left as-is.

## Agent safety & capability surface

### A dead MCP server keeps reading as Running until someone stops it
- **Where:** `crates/lucidos-engine/src/mcp/mod.rs` (the `running` registry), `crates/lucidos-engine/src/mcp/client.rs` (`request`)
- **Gap:** Nothing removes a server from the registry when its process dies. Settings keeps showing it as "Running, this session", with its tools priced into every request. `get_tool_definitions` keeps offering them until the user presses Stop or the engine restarts. Every call meanwhile fails with a clear error naming the server.
- **Why:** Death is only observed at call time, and not every call failure is death: a 30s timeout is not, nor is a tool-level error. Distinguishing them means a liveness concept the client does not have today. The frame cap added one case the engine causes deliberately, killing a server that breaks JSON-RPC framing. A server crashing on its own has always behaved this way.
- **Status:** Open. Closing it means marking the client dead on the failures that ARE terminal: a killed child, a closed stdout, a broken stdin pipe. `call_tool` would then evict such an entry, which also buys self-healing, since the next call restarts the server on demand.

### The chat command guard's middle-lane LLM judge is fallible
- **Where:** `docs/adr/0002-lucidos-agent-command-safety.md` § Consequences ("The LLM-judge is the weakest link and is fallible")
- **Gap:** The `run_bash`/`run_python` safety gate can both over-gate a safe command (friction) and, more importantly, miss a novel side-effect (a genuinely dangerous command slips through).
- **Why:** Safe and catastrophic cases are deterministic, but the ambiguous middle is decided by an LLM judge, and "is this a real side-effect?" is genuinely ambiguous — so false positives and false negatives are inherent.
- **Status:** Open by design — accepted trade-off; the reopen criterion is a too-high judge error rate (fall back to static-only or move inline).

### The command guard does not see through every shell-wrapper form
- **Where:** `crates/lucidos-engine/src/engine/command_guard.rs` (`unwrap_shell_command`, `catastrophic_reason`, `bash_destruction_scope`, `segment_heads`)
- **Gap:** **A wrapper behind a benign prefix.** `unwrap_shell_command` resolved the FIRST token, so `sudo bash -c '...'` and `env bash -c '...'` were not unwrapped and read as head `sudo`. The decorated forms (`\bash`, `"bash"`) are unwrapped, since 2026-08-06.
- **Why:** `unwrap_shell_command` is the one place the tail-discard in `tail_runs_more_commands` is sound. That soundness argument is written for a shell whose operands after the script set `$0`. Walking past a prefix means re-deriving it for whatever the prefix does with its own arguments.
- **Status:** **Closed.** `shell_token_index` now walks the whole preamble, so a shell behind a benign prefix OR an exec wrapper is unwrapped: `sudo bash -c`, `nohup bash -c`, `timeout 5 sh -c`, `flock <lock> bash -c`. The tail-discard is unaffected, since it still runs on the shell's own operands and the walk only decides WHICH token is the shell. Pinned by `a_wrapper_in_front_of_a_shell_still_unwraps_the_payload`.

  Two things it deliberately does not do. Unwrapping DISCARDS the preamble, so a code-injecting `VAR=` in it (`ENV=/tmp/rc bash -c 'echo hi'`) declines the unwrap rather than hand the fast path a bare inner command. A wrapper flag taking a SEPARATE value (`xargs -I {} sh -c`) also still hides the shell: without per-flag arity, `-0 grep` and `-I {}` are one shape.

  The other two forms closed on 2026-08-24, per `docs/plans/2026-08-24-command-guard-bypass-cluster.md`:
  - **Command substitution** is now classified. `substitution_bodies` extracts the inside of `$(...)`, backticks, `<(...)` and `>(...)`. `catastrophic_reason` and `bash_destruction_scope` recurse into each body behind a depth cap, so `echo $(rm -rf /)` hard-blocks instead of reading as head `echo`. An opener inside a single-quoted run is skipped, so a grep for the literal text is not a run. An unterminated opener is classified on its remainder.
  - **The raw head** is now the deliberate MATCHING rule rather than an accident. `segment_heads` (basenamed) derives what a grant stores; `segment_heads_as_written` (verbatim) is what a grant is matched against, so `Bash(ls:*)` covers `ls` and never `data/bin/ls`. The over-blocking worry that kept this open was about the two sharing one function, which they no longer do.

### An unattended coding-agent session auto-allowed anything the guard could not settle
- **Where:** `crates/lucidos-engine/src/engine/agent_permission.rs` (`classify_coding_agent_request`, `decide_unattended`), `docs/adr/0002-lucidos-agent-command-safety.md` § Addendum (2026-08-24)
- **Gap:** The unattended lane mapped `fallback_classify`'s `Safe` to `RequestVerdict::Benign`. So a shape the Safe fast path deliberately refuses was re-settled as an allow, with no card and no human: substitution, an `LD_PRELOAD=`/`PATH=` preamble, a path-qualified head, an out-of-workspace write, an executable git config. A `Bash` / `command_execution` request whose `command` could not be read fell to the same default. A stored session grant covered the same shapes, and on that lane it is checked BEFORE classification.
- **Why:** The lane was written to answer the three verdicts the classifier produced, and "the static pass declined" was not one of them: it arrived as the absence of a verdict.
- **Status:** **Closed (2026-08-24)** by `docs/plans/2026-08-24-command-guard-bypass-cluster.md`. A refusal is now `RequestVerdict::Unclassified`: it denies whatever the grant holds, and no stored grant covers one. Every unattended deny records the ordinary request/resolved pair, so the run is diagnosable. A merely UNRECOGNISED head (`cargo build`) still runs, which is the line the ADR addendum draws and defends. **One residual, accepted rather than overlooked:** the refusal set is coarser than an attack shape, so a `/tmp` log redirect, a `./scripts/x.sh` head and `sort /etc/passwd` are denied unattended too. Separating them needs per-head flag arity; a deny costs one request, not the run.
- **Superseded:** the unattended lane is gone. Every coding-agent session now takes the workspace's grants and a card, and the trust decision sits at spawn (`docs/plans/2026-11-09-coding-agents-trust-by-provenance.md`).

### The chat and trigger lane still settles a fast-path-REFUSED shape as Safe
- **Where:** `crates/lucidos-engine/src/engine/command_guard.rs` (`fallback_classify`), against the entry above, which fixed the same predicate on the coding-agent lane
- **Gap:** `JudgeInput.fast_path_refused` says the Safe fast path actively REFUSED this text, rather than merely missing its head: a command substitution, a code-injecting `VAR=` preamble, a path-qualified head, or a write outside the workspace. `agent_permission` reads that flag and denies. `fallback_classify` ignores it, so with the judge off, `bash -c "$(cat data/payload.sh)"` runs with no card on chat and auto-allows on a trigger. A judge that errors no longer reaches this path: it asks (ADR 0002, 2026-10-09 addendum). One predicate, two answers.
- **Why:** Not an oversight, and not cheap to close. `static_classify` makes EVERY python decline a Refusal, so returning `IrreversibleDanger` for the flag deletes the `ReversibleDanger` checkpoint lane for `run_python` outright and leaves `python_destruction_scope` dead. On bash it moves `echo "$(date +%F)" >> data/artifacts/report.md`, `./scripts/collect.sh` and `cmd > /tmp/out` from Safe to a permission card. It fails any trigger granted less than `Other`, including one granted exactly what the command does, since the derived category goes with it. That was written and reverted, unreviewed, on 2026-09-08.
- **Status:** **Closed (2026-11-01)** by the owner's decision in ADR 0002 § Addendum (2026-11-01): a refusal asks, as `IrreversibleDanger` with category `Other`. Harmless refusals asking while the judge is off is the accepted cost. A temp-dir redirect is an omission since the 2026-10-24 addendum, so it still runs. A Python destruction call that is the whole refusal keeps the checkpoint lane, which keeps `a_command_destroying_only_ignored_content_leaves_no_undo_card` valid. **Two residuals remain open:**
  - **A derived category outranks the refusal.** `static_side_effect_category` runs first, so `echo $(sh data/payload.sh) && curl -X POST …` carries `ExternalApi`. A trigger granted `external_api` runs the substitution body unattended. The coding-agent lane puts the refusal first. Flipping it fails `curl -H "Authorization: Bearer $(cat data/token)"` on such a trigger, so it needs a decision.
  - **A Python destruction on a variable path checkpoints.** `shutil.rmtree(os.environ['HOME'])` resolves no literal outside, so `python_destruction_scope` reads it as in-workspace and the checkpoint cannot restore it. This predates the fix, and only the judge catches it.

### AskUserQuestion is capped at 4 options and 4 questions
- **Where:** `docs/adr/0017-ask-user-question-four-option-cap.md`, `crates/lucidos-core/src/llm/tools/misc.rs` (`maxItems: 4`)
- **Gap:** A question asked via the agent's `ask_user_question` tool (and Claude Code's `AskUserQuestion`) can present at most 4 tappable options, and at most 4 questions per call.
- **Why:** Inherited from Claude Code's native `AskUserQuestion` schema (`maxItems: 4`); the mobile-first card fits ~4 buttons without scrolling.
- **Status:** Open — for more than 4 choices, enumerate the overflow in prose and take a free-text answer.

### Archive and cancel carry no parent-child check, so any thread can reach any thread
- **Where:** `crates/lucidos-agents-api/src/api/thread_reach.rs` (the gate), `crates/lucidos-agents-api/src/api/threads/archive.rs` (`archive_thread`), `crates/lucidos-agents-api/src/api/chat.rs` (`cancel_chat`); contrast `docs/adr/0043-parent-to-child-privileged-write.md` and `docs/adr/0083-sibling-threads-observe-never-direct.md`
- **Gap:** `POST /api/v1/threads/archive` and `POST /api/v1/chat/cancel` accept any thread id in the workspace and run no authorization ladder. The actor resolved from headers is display attribution only (ADR 0050). So a coding-agent subprocess reaching the loopback API can archive or cancel a sibling thread, or its own parent.
- **Why:** Both predate the thread-bound origin token. The messaging edge got the ladder when it shipped (`follow_up_child_thread` refuses unless `row.parent_thread_id == caller`), and the two older destructive verbs were never revisited. No LLM tool exposes either, so no agent reaches them by accident, which is why this went unnoticed.
- **Status:** **Closed (2026-08-17)** by `docs/plans/2026-08-17-archive-and-cancel-reach-self-and-descendants.md`. Both routes now run the ladder in `api::thread_reach`: a token-bearing caller reaches itself and its own descendants, and nothing further, with a 403 otherwise. A caller with no token is untouched: the user's device, the local API surface, the e2e suites. A threadless subprocess is refused rather than handed every thread, and a thread-bound caller cannot cancel everything by omitting `thread_id`. **One residual, and it belongs to the whole surface:** `/api/v1` has no authentication (*unattributed caller* in `docs/glossary.md`). So a subprocess that drops its token keeps full reach, and closing that is owed its own ADR.

### Three tool sources sit outside the gated registry tables
- **Where:** `crates/lucidos-core/src/llm/tools/mod.rs` (`FAMILIES`, `CHAT_TAIL`), against the splice in `crates/lucidos-agents-api/src/engine/chat/process/run.rs`; `docs/adr/0088-tool-schemas-are-gated-by-capability-not-trimmed.md` Consequences.
- **Gap:** ADR 0088 rules that a new tool family must state its gate, or state that it has none. The *type* enforces it for the two registry tables: a row cannot be written without a `Gate`. Three sources are spliced outside them and can still arrive resident by omission. `send_notification` is a bare `push` between the two tables. `capability_manifest::llm_tools()` contributes 14 grouped schemas with no gate concept at all. MCP-discovered tools come from running servers.
- **Why:** The wire ORDER is the first cache segment's prefix, and reordering it rewrites the tools tier for every workspace. `send_notification` sits between the two tables and the manifest set sits after it, so folding either into a table would move schemas. The manifest is also a different owner (`crate::capability_manifest`), whose declared-parity model has no gate field; adding one is its own change. MCP tools are a workspace's own configuration already, so they are gated in the only sense that applies.
- **Status:** Open, and narrowed rather than closed. Every hand-written flat family is in a table, pinned by `every_offered_schema_comes_from_a_gated_registry_row`. So the omission cannot happen where new families are actually added. Closing the rest means giving `capability_manifest` a gate field, which is worth doing when a grouped domain first turns out to be unusable somewhere.

### The always-loaded meter bills two of the three turn-tail blocks
- **Where:** `always_loaded_areas` in `crates/lucidos-agents-api/src/engine/chat/process/system_prompt.rs`, against `chat::process::turn_clock::current_time_block`.
- **Gap:** The meter behind `always_loaded_context_stays_under_budget` bills the `[ENGINE BUILD]` and `[CLIENT URL]` blocks, both halves each, but not `[CURRENT TIME]`. So roughly 60 characters of engine-authored labels and scaffolding ship on every turn outside the only meter that watches always-loaded text.
- **Why:** The clock moved to the tail under ADR 0084 and was never added to the meter; the other two were added when they moved. Adding the clock now would move the ratchet for an unrelated reason. That attribution is exactly what the ceiling's doc comment exists to keep honest.
- **Status:** Open, and small. Fold it in on the next deliberate move of `ALWAYS_LOADED_BUDGET_CHARS`, billing the labels rather than the reading. The timezone name and the timestamp are workspace and per-turn values, not engine-authored text.

### Not every HTTP route is agent-callable
- **Where:** `docs/adr/0018-capability-parity-manifest.md` (declared parity, not blanket parity), `crates/lucidos-core/src/capability_manifest/`
- **Gap:** Only capabilities declared in the capability-parity manifest are surfaced as LLM tools / CLI commands / SDK methods; many HTTP routes (backup schedules, disk usage, device registration, blobs, compose drafts, …) are UI/infra-only and not agent-reachable.
- **Why:** A blanket "every route everywhere" rule would generate nonsense tools; the manifest declares per-capability which surfaces get it, enforced by codegen (build fails on drift).
- **Status:** Open by design — add a capability to the manifest to expose it across surfaces.
