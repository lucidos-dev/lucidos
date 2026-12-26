import Foundation

/// A pairing secret from a QR or a link. It prints as a placeholder, so no log
/// can hold it.
public struct PairingSecret: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    let value: String

    public var description: String { "<pairing secret>" }
    public var debugDescription: String { description }
}

/// What a scan, a pasted link or a typed address asks for.
public struct ServerAddress: Equatable, Sendable {
    public let origin: ServerOrigin
    public let secret: PairingSecret?

    /// `PAIR_PARAM` in `lucidos-gateway-constants`.
    static let pairParam = "pair"

    /// Nil when the text is not a web address.
    public init?(_ text: String) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else { return nil }
        let named = text.contains("://")
        guard var parts = URLComponents(string: named ? text : "https://" + text),
              parts.user == nil, parts.password == nil
        else { return nil }
        if !named, let host = parts.host, Self.cannotHoldCertificate(host) {
            parts.scheme = ServerOrigin.Scheme.http.rawValue
        }
        guard let origin = ServerOrigin(parts: parts) else { return nil }
        self.origin = origin
        self.secret = Self.secret(in: parts)
    }

    /// An IP address, a bare name and a `.local` name get no public certificate.
    private static func cannotHoldCertificate(_ host: String) -> Bool {
        let host = host.lowercased()
        return host.contains(":") || !host.contains(".") || host.hasSuffix(".local")
            || host.allSatisfy { $0.isNumber || $0 == "." }
    }

    /// The fragment wins over the query, as in the web app.
    private static func secret(in parts: URLComponents) -> PairingSecret? {
        var fragment = URLComponents()
        fragment.percentEncodedQuery = parts.percentEncodedFragment
        let found = [fragment, parts].lazy
            .compactMap { $0.queryItems?.first { $0.name == pairParam } }
            .first
        guard let value = found?.value, !value.isEmpty else { return nil }
        return PairingSecret(value: value)
    }
}
