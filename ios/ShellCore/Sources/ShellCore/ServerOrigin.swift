import Foundation

/// The scheme, host and port of one server. The only thing the shell stores.
public struct ServerOrigin: Equatable, Hashable, Sendable {
    public enum Scheme: String, Sendable {
        case http
        case https

        var defaultPort: Int { self == .https ? 443 : 80 }
    }

    /// Where the gateway serves its picker and pairing screen.
    static let startPath = "/~/"

    public let scheme: Scheme
    /// Lowercase, and without brackets for an IPv6 address.
    public let host: String
    /// Nil when it is the scheme's default.
    public let port: Int?

    public init?(url: URL) {
        guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: true) else { return nil }
        self.init(parts: parts)
    }

    /// Reads back `description`.
    public init?(_ text: String) {
        guard let parts = URLComponents(string: text) else { return nil }
        self.init(parts: parts)
    }

    /// From the parts WebKit gives for a frame, where port 0 means the default.
    public init?(scheme: String, host: String, port: Int) {
        guard let scheme = Scheme(rawValue: scheme.lowercased()) else { return nil }
        let host = host.trimmingCharacters(in: CharacterSet(charactersIn: "[]")).lowercased()
        guard !host.isEmpty, (0...65535).contains(port) else { return nil }
        self.scheme = scheme
        self.host = host
        self.port = port == 0 || port == scheme.defaultPort ? nil : port
    }

    init?(parts: URLComponents) {
        guard let scheme = parts.scheme, let host = parts.host else { return nil }
        self.init(scheme: scheme, host: host, port: parts.port ?? 0)
    }

    /// The host as a person reads it, with a port when it is not the default.
    public var label: String {
        let shown = host.contains(":") ? "[\(host)]" : host
        return port.map { "\(shown):\($0)" } ?? shown
    }

    /// The page to open. It never carries a pairing secret.
    public var startURL: URL? { URL(string: description + Self.startPath) }

    /// A certificate proves the host, so this one move needs no question.
    func isSecureUpgrade(to other: ServerOrigin) -> Bool {
        scheme == .http && other.scheme == .https && host == other.host
    }
}

extension ServerOrigin: CustomStringConvertible {
    public var description: String { "\(scheme.rawValue)://\(label)" }
}
