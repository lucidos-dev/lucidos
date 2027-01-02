import Foundation

/// The names both sides of the shell bridge agree on.
/// `ios/bridge-fixtures/names.json` pins them for the web build.
public enum Bridge {
    /// The `WKScriptMessageHandler` the page posts to.
    public static let handler = "lucidosShell"
    /// The window event that carries a `ShellMessage`.
    public static let event = "lucidos-shell"
    public static let protocolVersion = 1
}

/// Who sent a message or asked for a capture, as WebKit reports the frame.
public struct FrameSender: Equatable, Sendable {
    public let isMainFrame: Bool
    public let origin: ServerOrigin?

    public init(isMainFrame: Bool, origin: ServerOrigin?) {
        self.isMainFrame = isMainFrame
        self.origin = origin
    }
}

/// What the page says to the shell.
public enum PageMessage: Equatable, Sendable {
    case pageReady
    case pairingSecretRequested
    case keyboardOwned
    case changeServerShown(Bool)
    case changeServerRequested
    case callStarted
    case callEnded
    /// A newer page may send this. It is answered, and changes nothing.
    case unknown

    public init(body: Any) {
        let body = body as? [String: Any]
        switch body?["type"] as? String {
        case "page-ready": self = .pageReady
        case "pairing-secret-requested": self = .pairingSecretRequested
        case "keyboard-owned": self = .keyboardOwned
        case "change-server-shown":
            guard let shown = body?["shown"] as? Bool else { self = .unknown; return }
            self = .changeServerShown(shown)
        case "change-server-requested": self = .changeServerRequested
        case "call-started": self = .callStarted
        case "call-ended": self = .callEnded
        default: self = .unknown
        }
    }
}

/// The answer to one `PageMessage`.
public enum ShellReply: Equatable, Sendable {
    case shellReady(server: ServerOrigin)
    case pairingSecret(PairingSecret?)
    case accepted
    /// The shell will not do this, such as a call on a plain `http` page.
    case refused
    case unknownMessage

    public var body: [String: Any] {
        switch self {
        case .shellReady(let server):
            ["type": "shell-ready", "protocol": Bridge.protocolVersion, "server": server.label]
        case .pairingSecret(let secret):
            ["type": "pairing-secret", "secret": secret?.value ?? NSNull() as Any]
        case .accepted: ["type": "accepted"]
        case .refused: ["type": "refused"]
        case .unknownMessage: ["type": "unknown-message"]
        }
    }
}

/// What the shell tells the page without being asked.
public enum ShellMessage: Equatable, Sendable {
    /// `height` is how much of the page the keyboard covers, in CSS pixels.
    case keyboardChanged(height: Double, durationMs: Double)
    /// iOS gave the microphone to something else, such as a phone call.
    case callInterrupted

    public var body: [String: Any] {
        switch self {
        case .keyboardChanged(let height, let durationMs):
            ["type": "keyboard-changed", "height": height, "duration_ms": durationMs]
        case .callInterrupted: ["type": "call-interrupted"]
        }
    }
}
