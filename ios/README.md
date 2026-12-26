# The iOS shell

A small Swift app around one web view. It loads the web build from the user's
own server. Swift covers what a page cannot do on an iPhone: keyboard timing,
the microphone session and the screens shown before a page exists. The reasons
are in [ADR 0938](../docs/adr/0938-ios-shell-is-swift-around-one-webview.md).

| Path | Holds |
|---|---|
| `ShellCore/` | Every rule, without UIKit. Its tests run on Linux. |
| `App/` | The UIKit app. It reports events to `ShellSession` and does what comes back. |
| `bridge-fixtures/` | The messages between app and page. Swift and Vitest both read them. |
| `project.yml` | The project, for XcodeGen. The `.xcodeproj` is not committed. |

A new rule goes in `ShellCore` with a test. The web half of the bridge is
`crates/lucidos-app/src/utils/iosShell.ts`.

## Check without a Mac

```bash
./scripts/ios-check.sh
```

It runs the `ShellCore` tests and finds syntax errors in the app. It does not
type-check UIKit code. Only Xcode does.

## Build and install

You need a Mac with Xcode 26 or later, an Apple ID and an iPhone on iOS 16.4 or
later. Older versions lack a Bluetooth option the app uses.

1. Install XcodeGen: `brew install xcodegen`.
2. Generate the project from the repository root: `xcodegen --spec ios/project.yml`.
3. Open `ios/Lucidos.xcodeproj`. Under **Signing & Capabilities**, pick your team.
   If Apple says the bundle ID is taken, use one of your own.
4. Connect the iPhone and turn on **Developer Mode** in its settings, under
   **Privacy & Security**.
5. Choose the iPhone as the target and press **Run**.

XcodeGen writes the project anew each time, so keep a lasting change in
`project.yml`. With a free Apple ID the app stops opening after seven days.

Compile first without a phone or a team:

```bash
xcodebuild -project ios/Lucidos.xcodeproj -scheme Lucidos \
  -destination 'generic/platform=iOS Simulator' build
```

## Look at these first

The app was written without the iOS SDK. Apple's documentation does not settle
these points:

| Where in `App/Sources` | Assumption | If it is wrong |
|---|---|---|
| `Page.swift`, `stopFollowingKeyboard` | Removing the web view's keyboard observers stops WebKit from moving the page | The composer moves twice, or jumps |
| `Page.swift`, `scrollViewDidScroll` | Resetting the scroll position stops WebKit from scrolling to a field | The page slides up under the header |
| `Page.swift`, `isCancellation` | WebKit error 102 means a policy answer stopped the load | A download shows **Can't reach Lucidos** |
| `Page.swift`, `colorWatch` | `themeColor` can be observed | The status bar text has the wrong colour |
| `CallAudio.swift`, `options` | `.mixWithOthers` keeps WebKit's audio from interrupting ours, and a phone call still does | A call ends as it starts, or a phone call does not end it |
| `PageUI.swift`, `requestMediaCapturePermissionFor` | After `.prompt`, one answer holds until the page reloads | Every call asks for the microphone again |
| `PageWindow.swift` | The script controller of a new window's configuration can be replaced | Opening a window fails |
| `ShellViewController.swift`, `perform` | The app state is reliable while the scene connects | The first launch shows an empty screen |
| `Style.swift` | `AttributedString(_:attributes:)` exists in this form | It does not compile |

## Device checklist

Use a real iPhone. Record pass or fail for each line.

**Connect and pair**

- [ ] Scan the QR from **Settings → Access**. The phone pairs by itself.
- [ ] Refuse the camera. The screen says so, and the address field works.
- [ ] Type an `http` address that redirects to a name. **Use this address?** names
      both.
- [ ] Open an `http` server on the same network.
- [ ] Open a site that is not Lucidos. **That isn't Lucidos** shows, and the next
      launch does not go there. A page there that wants the camera gets none.
- [ ] Open a workspace that is stopped. Its startup page shows, then the workspace.
- [ ] Turn the server off. **Can't reach Lucidos** shows, and **Try again** works
      once it is back. A scan still pairs after that.
- [ ] Scan the QR of a server with an older web build. Its own pairing form shows,
      with the native strip under it. No `ldp_` text is in web storage (Safari Web
      Inspector).
- [ ] Pair with that older build by its scanner, by code on `http`, and by a pasted
      link through an `http` proxy. **Install Lucidos first** never shows.
- [ ] **Change server** works from the strip, and from **Settings → Access**.
- [ ] Quit and open the app. It goes straight to the workspace.

**Keyboard**

- [ ] Record the composer in slow motion as the keyboard opens and closes. No gap
      and no overlap shows.
- [ ] Repeat with the emoji keyboard, after turning the phone, and with **Reduce
      Motion** on.
- [ ] Focus a field in Settings and one in an app. Both stay visible.

**Calls** (detach the debugger, which keeps an app awake)

- [ ] Start a call. iOS asks once for the app, then once for the server. A second
      call asks nothing.
- [ ] Refuse it. The message names the iPhone's Settings.
- [ ] End the call. The orange microphone dot goes out.
- [ ] Open the microphone picker without a call. No dot shows.
- [ ] Lock the phone during a call. Write down whether both sides still hear each
      other after one minute.
- [ ] Take a phone call during a call. The Lucidos call ends, and a notice says
      why.
- [ ] Repeat a call with Bluetooth headphones.

**The rest**

- [ ] Allow a permission card with a code confirmed on another paired device. A
      second card asks for none. After a reload the next card asks again.
- [ ] Save a file from the workspace, and one from inside an app.
- [ ] Attach a photo from the camera.
- [ ] Open an app. It can neither use the bridge nor open the microphone.
- [ ] Leave the app for an hour and come back. The page is there, or loads again.

If a locked phone cuts the call, stop and report it. The fallback is a native
microphone behind the `CallPorts` interface, and that needs a plan of its own.

## Before TestFlight

- Add `PrivacyInfo.xcprivacy`. Apple requires a declared reason for
  `UserDefaults`, which holds the server address.
- Register the final bundle ID. `com.lucidos.ios` is a placeholder.
- Replace the code for permission cards with an approval on the phone itself.
  That is a security change with its own plan.

## Message for the Mac thread

Paste this into a new coding-agent thread on the Lucidos repository, in the
Lucidos that runs on the Mac:

```text
Build the iOS shell in ios/ and get it onto my iPhone.

First make sure this checkout has ios/README.md. If it does not, main is behind:
say so and stop.

Read ios/README.md, docs/adr/0938-ios-shell-is-swift-around-one-webview.md and
ios/ShellCore/Sources/ShellCore/ShellSession.swift. The app was written on Linux
and has never been compiled.

1. Install XcodeGen if it is missing, generate the project and compile for the
   simulator. Fix what the compiler finds.
2. Go through "Look at these first" in the README. Test in the simulator what
   you can.
3. Keep every rule in ShellCore, with a test. Do not change
   ios/bridge-fixtures/ without changing both sides. Run ./scripts/ios-check.sh
   after each fix.
4. Tell me when to connect the iPhone and which team to pick. Then take me
   through the device checklist, a few lines at a time, and record each result.
5. If a locked phone cuts a call, do not build a workaround. Report it.

Finish with the checklist results and what you changed.
```
