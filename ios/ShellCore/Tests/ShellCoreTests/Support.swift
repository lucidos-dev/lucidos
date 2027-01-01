import Foundation
@testable import ShellCore

let repoRoot = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    .deletingLastPathComponent().deletingLastPathComponent()

func repoText(_ path: String) throws -> String {
    try String(contentsOf: repoRoot.appendingPathComponent(path), encoding: .utf8)
}

func origin(_ text: String) -> ServerOrigin { ServerOrigin(text)! }

func url(_ text: String) -> URL { URL(string: text)! }

func mainFrame(_ text: String) -> FrameSender { FrameSender(isMainFrame: true, origin: origin(text)) }

let home = "https://mymac.example.ts.net"
let secretText = "ldp_abcdefghijklmnopqrstuvwxyz"
let link = "\(home)/~/#pair=\(secretText)"

extension ShellSession {
    /// Loads the current attempt's page, as WebKit reports it.
    @discardableResult
    mutating func loadPage(at address: String, _ answer: PageAnswer = .lucidos) -> [Effect] {
        loadStarted()
        return pageCommitted(url(address)) + pageFinished(answer)
    }

    mutating func follow(_ address: String) -> (verdict: NavigationVerdict, effects: [Effect]) {
        decide(Navigation(url: url(address), isMainFrame: true))
    }

    mutating func say(_ message: PageMessage, from address: String = home) -> (reply: ShellReply, effects: [Effect]) {
        receive(message, from: mainFrame(address))
    }

    static func connected(to address: String = home) -> ShellSession {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: address)
        session.loadPage(at: address)
        return session
    }
}
