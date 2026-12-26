import Foundation
import Testing
@testable import ShellCore

/// A QR scan and a pasted link both arrive as this text.
@Suite struct PairingSecretTests {
    let other = "https://other.example.ts.net"

    func secret(_ session: inout ShellSession, at address: String = home) -> String? {
        session.loadPage(at: address)
        guard case .pairingSecret(let secret) = session.say(.pairingSecretRequested, from: address).reply else {
            Issue.record("the page got no answer")
            return nil
        }
        return secret?.value
    }

    @Test(arguments: [link, "  \(link)\n", "\(home)/~/?pair=\(secretText)"])
    func thePageGetsItOnce(text: String) {
        var session = ShellSession(saved: nil)
        let effects = session.connect(to: text)
        #expect(!"\(effects)".contains(secretText))
        #expect(secret(&session) == secretText)
        #expect(session.say(.pairingSecretRequested).reply == .pairingSecret(nil))
        #expect(secret(&session) == nil)
    }

    @Test func aRetryKeepsIt() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        _ = session.loadFailed(wasCancelled: false)
        let effects = session.retry()
        #expect(!"\(effects)".contains(secretText))
        #expect(secret(&session) == secretText)
        #expect(secret(&session) == nil)
    }

    @Test func anAcceptedServerGetsIt() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: "http://100.101.102.103:5252/~/#pair=\(secretText)")
        session.loadStarted()
        _ = session.follow("\(home)/~/")
        #expect(session.say(.pairingSecretRequested).reply == .refused)
        _ = session.acceptServer()
        #expect(secret(&session) == secretText)
        #expect(secret(&session) == nil)
    }

    @Test(arguments: [true, false]) func anotherServerNeverGetsIt(firstWasReachable: Bool) {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        if firstWasReachable { session.loadPage(at: home) } else { _ = session.loadFailed(wasCancelled: false) }
        _ = session.changeServer()
        _ = session.connect(to: other)
        #expect(secret(&session, at: other) == nil)
    }

    @Test func aNewScanReplacesIt() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        _ = session.changeServer()
        _ = session.connect(to: "\(other)/~/#pair=ldp_second")
        #expect(secret(&session, at: other) == "ldp_second")
    }
}
