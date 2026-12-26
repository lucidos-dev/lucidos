import Foundation

/// What fills the app's window.
public enum Screen: Equatable, Sendable {
    /// `address` fills the field, and `invalid` says it was refused.
    case connect(address: String, invalid: Bool)
    case web
    case confirmServer(from: ServerOrigin, to: ServerOrigin)
    case unreachable(ServerOrigin)
    case notLucidos(ServerOrigin)
}

/// The bar under the page that names the server and offers **Change server**.
public struct NativeStrip: Equatable, Sendable {
    public let server: String
    /// A scan could not pair by itself, because the page is older than the shell.
    public let finishPairingOnPage: Bool
}

/// Work the app does for the session, in order.
public enum Effect: Equatable, Sendable {
    case load(URL)
    /// Stop the load and drop the page.
    case clearPage
    case save(ServerOrigin)
    case forget
    /// Hand the address to iOS, which opens Safari, Mail or Phone.
    case openOutside(URL)
    /// Show a page of the same server over this one, without the bridge.
    case openSheet(URL)
    case send(ShellMessage)
    case startCallAudio
    /// End the audio session and any microphone capture in the page.
    case endCallAudio
}

public struct Navigation: Equatable, Sendable {
    public let url: URL
    public let isMainFrame: Bool
    public let isDownload: Bool

    public init(url: URL, isMainFrame: Bool, isDownload: Bool = false) {
        self.url = url
        self.isMainFrame = isMainFrame
        self.isDownload = isDownload
    }
}

public enum NavigationVerdict: Equatable, Sendable {
    case allow
    case cancel
    case download
}

/// What a finished page turned out to be.
public enum PageAnswer: Equatable, Sendable {
    /// It carries the web build's tag. That never makes a host trusted.
    case lucidos
    /// The gateway's own page while a workspace starts. It opens the workspace
    /// by itself, and has no build tag.
    case startup
    case other(status: Int?)

    /// The gateway puts this header on its startup page.
    public static let startupHeader = "x-lucidos-boot-splash"
}

public enum CaptureKind: Equatable, Sendable {
    case camera
    case microphone
    case cameraAndMicrophone

    var usesMicrophone: Bool { self != .camera }
}

/// Every rule of the iOS shell. The app reports what happened, then does the
/// effects it gets back.
public struct ShellSession: Sendable {
    /// One try to reach a server the user scanned, typed or accepted.
    private struct Attempt {
        var origin: ServerOrigin
        var secret: PairingSecret?
        let scanned: Bool
        /// A Lucidos page has loaded from this server.
        var reachedLucidos = false
    }

    /// What the loaded page has said. Every new page starts over.
    private struct Page {
        var origin: ServerOrigin?
        var finished = false
        var ready = false
        var ownsKeyboard = false
        var showsChangeServer = false
        var onCall = false
    }

    public private(set) var screen: Screen
    private var saved: ServerOrigin?
    private var attempt: Attempt?
    private var page = Page()
    private var isLoading = false
    private var keyboardHeight = 0.0

    public init(saved: ServerOrigin?) {
        self.saved = saved
        screen = .connect(address: "", invalid: false)
    }

    public var strip: NativeStrip? {
        guard screen == .web, let attempt, !page.showsChangeServer else { return nil }
        return NativeStrip(
            server: attempt.origin.label,
            finishPairingOnPage: attempt.scanned && page.finished && !page.ready
        )
    }

    /// While false, WebKit moves the page for the keyboard as it always has.
    public var pageOwnsKeyboard: Bool { page.ownsKeyboard }

    // MARK: Choosing a server

    public mutating func launch() -> [Effect] {
        guard let saved else { return [] }
        return open(Attempt(origin: saved, secret: nil, scanned: false))
    }

    /// From the QR scanner or the address field.
    public mutating func connect(to text: String) -> [Effect] {
        guard let address = ServerAddress(text) else {
            screen = .connect(address: text, invalid: true)
            return []
        }
        return open(Attempt(origin: address.origin, secret: address.secret, scanned: address.secret != nil))
    }

    public mutating func retry() -> [Effect] {
        guard case .unreachable = screen, let attempt else { return [] }
        return open(attempt)
    }

    public mutating func acceptServer() -> [Effect] {
        guard case .confirmServer(_, let next) = screen, var attempt else { return [] }
        attempt.origin = next
        attempt.reachedLucidos = false
        return open(attempt)
    }

    public mutating func changeServer() -> [Effect] {
        let address = attempt?.origin.description ?? ""
        attempt = nil
        saved = nil
        screen = .connect(address: address, invalid: false)
        return dropPage() + [.clearPage, .forget]
    }

    private mutating func open(_ next: Attempt) -> [Effect] {
        guard let url = next.origin.startURL else { return [] }
        attempt = next
        screen = .web
        return dropPage() + [.load(url)]
    }

    // MARK: Loading

    public mutating func decide(_ navigation: Navigation) -> (verdict: NavigationVerdict, effects: [Effect]) {
        guard navigation.isMainFrame else { return (inFrame(navigation), []) }
        guard screen == .web else { return (.cancel, []) }
        if let outside = Self.outsideURL(navigation.url) { return (.cancel, [.openOutside(outside)]) }
        if navigation.isDownload, isOwnFile(navigation.url) { return (.download, []) }
        guard let attempt, let target = ServerOrigin(url: navigation.url) else { return (.cancel, []) }
        if target == attempt.origin { return (.allow, []) }
        guard isLoading else { return (.cancel, [.openOutside(navigation.url)]) }
        if attempt.origin.isSecureUpgrade(to: target) {
            self.attempt?.origin = target
            return (.allow, [])
        }
        screen = .confirmServer(from: attempt.origin, to: target)
        return (.cancel, dropPage() + [.clearPage])
    }

    /// The same question from a window the page opened. The window stays on the
    /// server, and any other address leaves the app.
    public func decideInWindow(_ navigation: Navigation) -> (verdict: NavigationVerdict, effects: [Effect]) {
        guard navigation.isMainFrame else { return (inFrame(navigation), []) }
        if navigation.isDownload { return (isOwnFile(navigation.url) ? .download : .cancel, []) }
        let effects = openWindow(navigation.url)
        return effects == [.openSheet(navigation.url)] ? (.allow, []) : (.cancel, effects)
    }

    /// An app's frame has an origin of its own, so its files cannot be matched to
    /// the server. Safari saves them too.
    private func inFrame(_ navigation: Navigation) -> NavigationVerdict {
        guard navigation.isDownload else { return .allow }
        return screen == .web && page.origin != nil && page.origin == attempt?.origin ? .download : .cancel
    }

    /// The page asked for a new window.
    public func openWindow(_ url: URL) -> [Effect] {
        if let outside = Self.outsideURL(url) { return [.openOutside(outside)] }
        guard let target = ServerOrigin(url: url) else { return [] }
        return target == attempt?.origin ? [.openSheet(url)] : [.openOutside(url)]
    }

    public mutating func loadStarted() {
        isLoading = true
    }

    public mutating func pageCommitted(_ url: URL) -> [Effect] {
        let ended = dropPage()
        page.origin = ServerOrigin(url: url)
        return ended
    }

    public mutating func pageFinished(_ answer: PageAnswer) -> [Effect] {
        guard screen == .web, let attempt, page.origin == attempt.origin else { return [] }
        switch answer {
        case .lucidos:
            page.finished = true
            self.attempt?.reachedLucidos = true
            guard saved != attempt.origin else { return [] }
            saved = attempt.origin
            return [.save(attempt.origin)]
        case .startup:
            return []
        case .other(let status?) where status >= 500:
            screen = .unreachable(attempt.origin)
        case .other:
            if attempt.reachedLucidos {
                page.finished = true
                return []
            }
            screen = .notLucidos(attempt.origin)
        }
        return dropPage() + [.clearPage]
    }

    /// `wasCancelled` covers a load the shell or a newer load stopped.
    public mutating func loadFailed(wasCancelled: Bool) -> [Effect] {
        isLoading = false
        guard !wasCancelled, screen == .web, let attempt else { return [] }
        screen = .unreachable(attempt.origin)
        return dropPage() + [.clearPage]
    }

    /// iOS closed the page's process, often while the app was in the background.
    public mutating func pageProcessDied() -> [Effect] {
        guard screen == .web, let attempt else { return dropPage() }
        return open(attempt)
    }

    private mutating func dropPage() -> [Effect] {
        let wasOnCall = page.onCall
        page = Page()
        isLoading = false
        return wasOnCall ? [.endCallAudio] : []
    }

    private func isOwnFile(_ url: URL) -> Bool {
        guard page.origin != nil, page.origin == attempt?.origin else { return false }
        switch url.scheme?.lowercased() {
        case "data": return true
        case "blob": return ServerOrigin(String(url.absoluteString.dropFirst("blob:".count))) == attempt?.origin
        default: return ServerOrigin(url: url) == attempt?.origin
        }
    }

    /// `SAFARI_SCHEME_PREFIX` in the SDK. The web app puts it before a link that
    /// should open in Safari.
    static let safariPrefix = "x-safari-"

    private static func outsideURL(_ url: URL) -> URL? {
        let text = url.absoluteString
        if text.lowercased().hasPrefix(safariPrefix) {
            let target = URL(string: String(text.dropFirst(safariPrefix.count)))
            return target.flatMap { ServerOrigin(url: $0) == nil ? nil : $0 }
        }
        return ["mailto", "tel", "sms"].contains(url.scheme?.lowercased()) ? url : nil
    }

    // MARK: The bridge

    private func trusts(_ sender: FrameSender) -> Bool {
        guard screen == .web, sender.isMainFrame, let origin = sender.origin else { return false }
        return origin == attempt?.origin && origin == page.origin
    }

    public mutating func receive(_ message: PageMessage, from sender: FrameSender) -> (reply: ShellReply, effects: [Effect]) {
        guard trusts(sender), let attempt else { return (.refused, []) }
        switch message {
        case .pageReady:
            page.ready = true
            return (.shellReady(server: attempt.origin), [])
        case .pairingSecretRequested:
            self.attempt?.secret = nil
            return (.pairingSecret(attempt.secret), [])
        case .keyboardOwned:
            page.ownsKeyboard = true
            return (.accepted, [.send(.keyboardChanged(height: keyboardHeight, durationMs: 0))])
        case .changeServerShown(let shown):
            page.showsChangeServer = shown
            return (.accepted, [])
        case .changeServerRequested:
            return (.accepted, changeServer())
        case .callStarted:
            guard attempt.origin.scheme == .https else { return (.refused, []) }
            guard !page.onCall else { return (.accepted, []) }
            page.onCall = true
            return (.accepted, [.startCallAudio])
        case .callEnded:
            return (.accepted, endCall())
        case .unknown:
            return (.unknownMessage, [])
        }
    }

    // MARK: Keyboard, microphone and camera

    public mutating func keyboardMoved(_ move: KeyboardMove) -> [Effect] {
        let height = move.coveredHeight
        guard height != keyboardHeight else { return [] }
        keyboardHeight = height
        guard page.ownsKeyboard else { return [] }
        return [.send(.keyboardChanged(height: height, durationMs: move.durationMs))]
    }

    /// Whether iOS may ask the user to let this page capture. The shell never
    /// answers for the user, because any site can carry the build tag.
    /// A page that never spoke the bridge cannot announce a call, so it may ask
    /// at any time, as in Safari.
    public func mayAskForCapture(_ kind: CaptureKind, by sender: FrameSender) -> Bool {
        guard trusts(sender), sender.origin == saved, sender.origin?.scheme == .https else { return false }
        return !kind.usesMicrophone || !page.ready || page.onCall
    }

    /// iOS took the audio session away, for a phone call as an example.
    public mutating func audioInterrupted() -> [Effect] {
        page.onCall ? [.send(.callInterrupted)] + endCall() : []
    }

    private mutating func endCall() -> [Effect] {
        guard page.onCall else { return [] }
        page.onCall = false
        return [.endCallAudio]
    }
}
