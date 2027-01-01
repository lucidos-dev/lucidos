import AVFoundation
import ShellCore
import UIKit
import WebKit

/// Reports what happened to `ShellSession`, does the effects it returns and
/// draws its screen. Every rule lives there.
final class ShellViewController: UIViewController {
    private var session = ShellSession(saved: SavedServer.read())

    private let pageArea = UIView()
    private let waiting = UIActivityIndicatorView(style: .medium)
    private lazy var strip = StripView { [weak self] in self?.changeServer() }
    private var areaEndsAtStrip: NSLayoutConstraint?
    private var areaEndsAtEdge: NSLayoutConstraint?

    private let pageUI = PageUI()
    private var mainPage: Page?
    private var pageBottom: NSLayoutConstraint?
    /// Every window a page asked for. The newest is last.
    private var windows: [PageWindow] = []
    /// A page to load when the app is back on the screen.
    private var postponedPage: URL?
    private lazy var downloads = Downloads(
        share: { [weak self] in self?.share($0) },
        failed: { [weak self] in self?.tell("The download did not finish.") }
    )

    private var nativeView: ScreenView?
    private var shownScreen: Screen?

    private var keyboardFrame: CGRect?
    private var keyboardIsUp = false
    private var coveredHeight = 0.0
    private var pageFrame: CGRect?

    // MARK: Life

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        pageUI.host = self
        layOut()
        observe(UIResponder.keyboardWillChangeFrameNotification, #selector(keyboardWillMove))
        observe(UIResponder.keyboardDidHideNotification, #selector(keyboardDidHide))
        observe(AVAudioSession.interruptionNotification, #selector(audioInterrupted))
        observe(AVAudioSession.mediaServicesWereResetNotification, #selector(audioReset))
        apply(session.launch())
    }

    /// UIKit and AVFAudio post all of these on the main thread.
    private func observe(_ name: Notification.Name, _ action: Selector) {
        NotificationCenter.default.addObserver(self, selector: action, name: name, object: nil)
    }

    private func layOut() {
        for part in [pageArea, strip] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
        }
        waiting.translatesAutoresizingMaskIntoConstraints = false
        pageArea.addSubview(waiting)
        let toStrip = pageArea.bottomAnchor.constraint(equalTo: strip.topAnchor)
        areaEndsAtStrip = toStrip
        areaEndsAtEdge = pageArea.bottomAnchor.constraint(equalTo: view.bottomAnchor)
        NSLayoutConstraint.activate([
            pageArea.topAnchor.constraint(equalTo: view.topAnchor),
            pageArea.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            pageArea.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            toStrip,
            strip.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            strip.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            strip.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            waiting.centerXAnchor.constraint(equalTo: pageArea.centerXAnchor),
            waiting.centerYAnchor.constraint(equalTo: pageArea.centerYAnchor),
        ])
    }

    /// The page's own header sits behind the status bar.
    override var preferredStatusBarStyle: UIStatusBarStyle {
        guard session.screen == .web, let color = mainPage?.webView.themeColor else { return .default }
        var red: CGFloat = 0, green: CGFloat = 0, blue: CGFloat = 0
        guard color.getRed(&red, green: &green, blue: &blue, alpha: nil) else { return .default }
        return 0.299 * red + 0.587 * green + 0.114 * blue < 0.5 ? .lightContent : .darkContent
    }

    // MARK: Effects

    private func apply(_ effects: [Effect]) {
        followKeyboard()
        effects.forEach(perform)
        render()
    }

    private func perform(_ effect: Effect) {
        switch effect {
        case .load(let url):
            clearPage()
            // iOS may cut off a load that starts in the background.
            if UIApplication.shared.applicationState == .background {
                postponedPage = url
            } else {
                openPage(url)
            }
        case .clearPage: clearPage()
        case .save(let origin): SavedServer.save(origin)
        case .forget: SavedServer.forget()
        case .openOutside(let url): UIApplication.shared.open(url)
        // WebKit loads the address into the window it asked for.
        case .openSheet: windows.last?.open(over: frontViewController)
        case .send(let message): mainPage?.send(message)
        case .startCallAudio:
            do {
                try CallAudio.start()
            } catch {
                // The page first hears that its call started, then that it ended.
                DispatchQueue.main.async { [weak self] in self?.endCallWithoutAudio() }
            }
        case .endCallAudio:
            mainPage?.endMicrophoneCapture()
            CallAudio.end()
        }
    }

    private func openPage(_ url: URL) {
        let configuration = WKWebViewConfiguration()
        configuration.allowsInlineMediaPlayback = true
        configuration.userContentController = PageScripts.withBridge(PageBridge { [weak self] message, sender in
            guard let self else { return .refused }
            let answer = session.receive(message, from: sender)
            apply(answer.effects)
            return answer.reply
        })
        let page = Page(configuration: configuration, host: self)
        mainPage = page
        let webView = page.webView
        webView.uiDelegate = pageUI
        // An empty web view is white, also in dark mode.
        webView.alpha = 0
        waiting.startAnimating()
        webView.translatesAutoresizingMaskIntoConstraints = false
        pageArea.addSubview(webView)
        let bottom = webView.bottomAnchor.constraint(equalTo: pageArea.bottomAnchor)
        pageBottom = bottom
        NSLayoutConstraint.activate([
            webView.topAnchor.constraint(equalTo: pageArea.topAnchor),
            webView.leadingAnchor.constraint(equalTo: pageArea.leadingAnchor),
            webView.trailingAnchor.constraint(equalTo: pageArea.trailingAnchor),
            bottom,
        ])
        page.load(url)
    }

    /// Takes the page away with everything it opened. A dialog, a window, a share
    /// sheet and a running download all belong to it.
    private func clearPage() {
        postponedPage = nil
        waiting.stopAnimating()
        pageUI.dismissOpenDialog()
        downloads.cancelAll()
        windows.forEach { $0.page.close() }
        windows = []
        mainPage?.close()
        mainPage = nil
        pageBottom = nil
        if presentedViewController != nil { dismiss(animated: false) }
    }

    /// Call this when the app comes back to the screen.
    func openPostponedPage() {
        guard let url = postponedPage else { return }
        postponedPage = nil
        openPage(url)
    }

    // MARK: Drawing

    private func render() {
        if let shown = session.strip { strip.show(shown) }
        let hasStrip = session.strip != nil
        strip.isHidden = !hasStrip
        if areaEndsAtStrip?.isActive != hasStrip {
            (hasStrip ? areaEndsAtEdge : areaEndsAtStrip)?.isActive = false
            (hasStrip ? areaEndsAtStrip : areaEndsAtEdge)?.isActive = true
        }
        guard session.screen != shownScreen else { return }
        shownScreen = session.screen
        draw(session.screen)
        setNeedsStatusBarAppearanceUpdate()
    }

    private func draw(_ screen: Screen) {
        let actions = MessageView.Actions(
            retry: { [weak self] in self?.retry() },
            accept: { [weak self] in self?.acceptServer() },
            changeServer: { [weak self] in self?.changeServer() }
        )
        switch screen {
        case .web: show(nil)
        case .unreachable(let server): show(MessageView.unreachable(server, actions))
        case .notLucidos(let server): show(MessageView.notLucidos(server, actions))
        case .confirmServer(let old, let new): show(MessageView.confirm(from: old, to: new, actions))
        case .connect(let address, let invalid):
            if !(nativeView is ConnectView) {
                show(ConnectView(
                    scan: { [weak self] in self?.scan() },
                    connect: { [weak self] in self?.connect(to: $0) }
                ))
            }
            (nativeView as? ConnectView)?.show(address: address, invalid: invalid)
        }
    }

    private func show(_ next: ScreenView?) {
        nativeView?.removeFromSuperview()
        nativeView = next
        if let next { view.fill(with: next) }
        UIAccessibility.post(notification: .screenChanged, argument: next)
    }

    private func tell(_ text: String) {
        let notice = UIAlertController(title: nil, message: text, preferredStyle: .alert)
        notice.addAction(UIAlertAction(title: "OK", style: .default))
        frontViewController.present(notice, animated: true)
    }

    private func share(_ file: URL) {
        let sheet = UIActivityViewController(activityItems: [file], applicationActivities: nil)
        sheet.completionWithItemsHandler = { [weak self] activity, isDone, _, _ in
            // After a cancelled choice, such as Save to Files, the sheet stays.
            if isDone || activity == nil { self?.downloads.delete(file) }
        }
        frontViewController.present(sheet, animated: true)
    }

    // MARK: Choosing a server

    private func connect(to text: String) {
        apply(session.connect(to: text))
    }

    private func retry() {
        apply(session.retry())
    }

    private func acceptServer() {
        apply(session.acceptServer())
    }

    private func changeServer() {
        apply(session.changeServer())
    }

    private func scan() {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: openScanner()
        case .notDetermined:
            Task {
                if await AVCaptureDevice.requestAccess(for: .video) { openScanner() } else { noteRefusedCamera() }
            }
        default: noteRefusedCamera()
        }
    }

    private func openScanner() {
        guard let scanner = QRScannerViewController(found: { [weak self] in self?.connect(to: $0) }) else {
            (nativeView as? ConnectView)?.showCameraNote("The camera is not available. Type the address instead.")
            return
        }
        present(scanner, animated: true)
    }

    private func noteRefusedCamera() {
        (nativeView as? ConnectView)?.showCameraNote(
            "Lucidos may not use the camera. Allow it for Lucidos in the iPhone's Settings, or type the address."
        )
    }

    // MARK: Keyboard

    @objc private func keyboardWillMove(_ notification: Notification) {
        guard let frame = notification.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
        keyboardFrame = frame
        let duration = notification.userInfo?[UIResponder.keyboardAnimationDurationUserInfoKey] as? TimeInterval
        reportKeyboard(duration: duration ?? 0)
    }

    @objc private func keyboardDidHide(_ notification: Notification) {
        keyboardIsUp = false
        followKeyboard()
    }

    /// The strip and a turn of the phone move the page under a resting keyboard.
    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        guard pageFrame != frameOnScreen() else { return }
        reportKeyboard(duration: 0)
    }

    private func frameOnScreen() -> CGRect? {
        guard let screen = view.window?.windowScene?.screen else { return nil }
        return pageArea.convert(pageArea.bounds, to: screen.coordinateSpace)
    }

    private func reportKeyboard(duration: TimeInterval) {
        pageFrame = frameOnScreen()
        guard let keyboardFrame, let pageFrame else { return }
        let move = KeyboardMove(keyboardFrame: keyboardFrame, pageFrame: pageFrame, duration: duration)
        coveredHeight = move.coveredHeight
        if coveredHeight > 0 { keyboardIsUp = true }
        apply(session.keyboardMoved(move))
    }

    /// A web view that stopped following the keyboard cannot start again. When an
    /// older page loads into it, the shell keeps that page above the keys.
    private func followKeyboard() {
        guard let page = mainPage else { return }
        let pageOwnsKeyboard = session.pageOwnsKeyboard
        page.isPinned = pageOwnsKeyboard
        if pageOwnsKeyboard, !keyboardIsUp { page.stopFollowingKeyboard() }
        pageBottom?.constant = pageOwnsKeyboard || page.webViewFollowsKeyboard ? 0 : -coveredHeight
    }

    // MARK: Audio

    @objc private func audioInterrupted(_ notification: Notification) {
        if CallAudio.isInterruptionStart(notification) { endCallWithoutAudio() }
    }

    @objc private func audioReset(_ notification: Notification) {
        endCallWithoutAudio()
    }

    private func endCallWithoutAudio() {
        apply(session.audioInterrupted())
    }
}

// MARK: The page and its windows

extension ShellViewController: PageHost {
    func page(_ page: Page, asksToOpen navigation: Navigation, answer: (NavigationVerdict) -> Void) {
        if page === mainPage {
            let decision = session.decide(navigation)
            answer(decision.verdict)
            apply(decision.effects)
        } else if window(of: page)?.isOpen == true {
            let decision = session.decideInWindow(navigation)
            answer(decision.verdict)
            apply(decision.effects)
        } else {
            answer(.cancel)
        }
    }

    func pageStartedLoading(_ page: Page) {
        if page === mainPage { session.loadStarted() }
    }

    func page(_ page: Page, committed url: URL) {
        guard page === mainPage else {
            window(of: page)?.hasContent = true
            return
        }
        page.webView.alpha = 1
        waiting.stopAnimating()
        apply(session.pageCommitted(url))
    }

    func page(_ page: Page, finishedAs answer: PageAnswer) {
        guard page === mainPage else { return }
        apply(session.pageFinished(answer))
    }

    func page(_ page: Page, failedAndWasCancelled wasCancelled: Bool) {
        if page === mainPage {
            apply(session.loadFailed(wasCancelled: wasCancelled))
        } else if !wasCancelled, let window = window(of: page), window.isOpen {
            close(window) { [weak self] in self?.tell("That page did not open.") }
        }
    }

    func page(_ page: Page, started download: WKDownload) {
        downloads.start(download)
        if let window = window(of: page), !window.hasContent { close(window) }
    }

    func pageProcessDied(_ page: Page) {
        if page === mainPage {
            apply(session.pageProcessDied())
        } else if let window = window(of: page) {
            close(window)
        }
    }

    func pageColorChanged(_ page: Page) {
        if page === mainPage { setNeedsStatusBarAppearanceUpdate() }
    }

    private func window(of page: Page) -> PageWindow? {
        windows.first { $0.page === page }
    }

    /// Without an animation, which would refuse the next thing to present.
    private func close(_ window: PageWindow, then: (() -> Void)? = nil) {
        pageUI.dismissOpenDialog()
        window.presentingViewController?.dismiss(animated: false, completion: then)
    }
}

extension ShellViewController: PageUIHost {
    var frontViewController: UIViewController {
        var front: UIViewController = self
        while let next = front.presentedViewController, !next.isBeingDismissed { front = next }
        return front
    }

    func openWindow(_ url: URL, configuration: WKWebViewConfiguration) -> WKWebView? {
        let effects = session.openWindow(url)
        guard !effects.isEmpty else { return nil }
        windows.removeAll { !$0.isOpen }
        let window = PageWindow(configuration: configuration, host: self) { [weak self] closed in
            closed.page.close()
            self?.windows.removeAll { $0 === closed }
        }
        window.page.webView.uiDelegate = pageUI
        windows.append(window)
        apply(effects)
        return window.page.webView
    }

    func windowClosedItself(_ webView: WKWebView) {
        if let window = windows.first(where: { $0.page.webView === webView }) { close(window) }
    }

    /// A window has no bridge, so no call or scanner of its own.
    func mayAskForCapture(_ kind: CaptureKind, by sender: FrameSender, in webView: WKWebView) -> Bool {
        webView === mainPage?.webView && session.mayAskForCapture(kind, by: sender)
    }
}
