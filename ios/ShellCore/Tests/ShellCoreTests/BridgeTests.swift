import Foundation
import Testing
@testable import ShellCore

private func json(_ name: String) throws -> Any {
    try JSONSerialization.jsonObject(with: Data(repoText("ios/bridge-fixtures/\(name).json").utf8))
}

private func same(_ one: Any, _ other: Any) -> Bool {
    (one as? NSDictionary) == (other as? NSDictionary)
}

@Suite struct BridgeFixtureTests {
    static let messages: [String: PageMessage] = [
        "page-ready": .pageReady,
        "pairing-secret-requested": .pairingSecretRequested,
        "keyboard-owned": .keyboardOwned,
        "change-server-shown": .changeServerShown(true),
        "change-server-hidden": .changeServerShown(false),
        "change-server-requested": .changeServerRequested,
        "call-started": .callStarted,
        "call-ended": .callEnded,
        "unknown": .unknown,
    ]

    @Test func theNamesMatch() throws {
        let names = try #require(json("names") as? [String: Any])
        #expect(names["handler"] as? String == Bridge.handler)
        #expect(names["event"] as? String == Bridge.event)
        #expect(names["protocol"] as? Int == Bridge.protocolVersion)
    }

    @Test func everyPageMessageReads() throws {
        let rows = try #require(json("from-page") as? [[String: Any]])
        for row in rows {
            let name = try #require(row["name"] as? String)
            let expected = try #require(Self.messages[row["same_as"] as? String ?? name], "\(name)")
            #expect(PageMessage(body: try #require(row["message"])) == expected, "\(name)")
        }
        let named = Set(rows.compactMap { $0["name"] as? String })
        #expect(Set(Self.messages.keys).subtracting(named) == ["unknown"])
    }

    @Test(arguments: ["text", 7, [1, 2]] as [any Sendable]) func anythingElseIsUnknown(body: any Sendable) {
        #expect(PageMessage(body: body) == .unknown)
    }

    @Test func theShellSaysWhatTheFixturesHold() throws {
        let fixtures = try #require(json("from-shell") as? [String: [[String: Any]]])
        let replies: [String: ShellReply] = [
            "shell-ready": .shellReady(server: origin(home)),
            "pairing-secret": .pairingSecret(PairingSecret(value: secretText)),
            "no-pairing-secret": .pairingSecret(nil),
            "accepted": .accepted,
            "refused": .refused,
            "unknown-message": .unknownMessage,
        ]
        let messages: [String: ShellMessage] = [
            "keyboard-changed": .keyboardChanged(height: 336, durationMs: 250),
            "call-interrupted": .callInterrupted,
        ]
        let said = replies.mapValues(\.body).merging(messages.mapValues(\.body)) { first, _ in first }
        let rows = (fixtures["replies"] ?? []) + (fixtures["messages"] ?? [])
        #expect(Set(rows.compactMap { $0["name"] as? String }) == Set(said.keys))
        for row in rows {
            let name = try #require(row["name"] as? String)
            #expect(same(try #require(row["message"]), try #require(said[name])), "\(name)")
        }
    }
}

@Suite struct BridgeTrustTests {
    @Test(arguments: [
        FrameSender(isMainFrame: false, origin: origin(home)),
        FrameSender(isMainFrame: false, origin: nil),
        FrameSender(isMainFrame: true, origin: nil),
        FrameSender(isMainFrame: true, origin: origin("http://mymac.example.ts.net")),
        FrameSender(isMainFrame: true, origin: origin("https://foreign.example.com")),
    ])
    func onlyTheServersMainFrameIsHeard(sender: FrameSender) {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        session.loadPage(at: home)
        for message in BridgeFixtureTests.messages.values {
            let answer = session.receive(message, from: sender)
            #expect(answer.reply == .refused)
            #expect(answer.effects == [])
        }
        for kind in [CaptureKind.camera, .microphone, .cameraAndMicrophone] {
            #expect(!session.mayAskForCapture(kind, by: sender))
        }
        #expect(session.strip != nil)
        #expect(!session.pageOwnsKeyboard)
        #expect(session.say(.pairingSecretRequested).reply != .pairingSecret(nil))
    }

    @Test func aPageIsNotHeardBeforeItLoads() {
        var session = ShellSession(saved: origin(home))
        _ = session.launch()
        #expect(session.say(.pageReady).reply == .refused)
    }

    @Test func aNewerPagesMessageChangesNothing() {
        var session = ShellSession.connected()
        let answer = session.say(.unknown)
        #expect(answer.reply == .unknownMessage)
        #expect(answer.effects == [])
    }
}

@Suite struct CaptureTests {
    let lan = "http://192.168.1.20:5252"

    @Test func aCallOwnsTheMicrophoneAndGivesItBack() {
        var session = ShellSession.connected()
        _ = session.say(.pageReady)
        #expect(!session.mayAskForCapture(.microphone, by: mainFrame(home)))
        #expect(session.say(.callStarted).effects == [.startCallAudio])
        #expect(session.say(.callStarted).effects == [])
        #expect(session.mayAskForCapture(.microphone, by: mainFrame(home)))
        #expect(session.say(.callEnded).effects == [.endCallAudio])
        #expect(session.say(.callEnded).effects == [])
        #expect(!session.mayAskForCapture(.microphone, by: mainFrame(home)))
        #expect(!session.mayAskForCapture(.cameraAndMicrophone, by: mainFrame(home)))
    }

    @Test func theCameraNeedsNoCall() {
        var session = ShellSession.connected()
        _ = session.say(.pageReady)
        #expect(session.mayAskForCapture(.camera, by: mainFrame(home)))
    }

    @Test func anOlderPageKeepsWhatSafariGives() {
        let session = ShellSession.connected()
        #expect(session.mayAskForCapture(.microphone, by: mainFrame(home)))
        #expect(session.mayAskForCapture(.cameraAndMicrophone, by: mainFrame(home)))
    }

    @Test func onlyASavedServerMayAsk() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        session.loadStarted()
        _ = session.pageCommitted(url(home))
        for kind in [CaptureKind.camera, .microphone, .cameraAndMicrophone] {
            #expect(!session.mayAskForCapture(kind, by: mainFrame(home)))
        }
        _ = session.pageFinished(.lucidos)
        #expect(session.mayAskForCapture(.camera, by: mainFrame(home)))
    }

    @Test func aStartupPageMayNotAsk() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: home)
        session.loadPage(at: home, .startup)
        #expect(!session.mayAskForCapture(.camera, by: mainFrame(home)))
    }

    @Test(arguments: [true, false]) func plainHttpGetsNoCapture(ready: Bool) {
        var session = ShellSession.connected(to: lan)
        if ready { _ = session.say(.pageReady, from: lan) }
        let answer = session.say(.callStarted, from: lan)
        #expect(answer.reply == .refused)
        #expect(answer.effects == [])
        #expect(!session.mayAskForCapture(.microphone, by: mainFrame(lan)))
        #expect(!session.mayAskForCapture(.camera, by: mainFrame(lan)))
    }

    @Test func anInterruptionEndsTheCall() {
        var session = ShellSession.connected()
        #expect(session.audioInterrupted() == [])
        _ = session.say(.pageReady)
        _ = session.say(.callStarted)
        #expect(session.audioInterrupted() == [.send(.callInterrupted), .endCallAudio])
        #expect(session.audioInterrupted() == [])
        #expect(!session.mayAskForCapture(.microphone, by: mainFrame(home)))
    }

    @Test func aNewPageEndsTheCall() {
        var session = ShellSession.connected()
        _ = session.say(.callStarted)
        #expect(session.pageCommitted(url(home)) == [.endCallAudio])
    }
}

@Suite struct KeyboardTests {
    let page = CGRect(x: 0, y: 0, width: 393, height: 852)

    func move(top: Double, height: Double = 336, page: CGRect? = nil) -> KeyboardMove {
        KeyboardMove(
            keyboardFrame: CGRect(x: 0, y: top, width: 393, height: height),
            pageFrame: page ?? self.page,
            duration: 0.25
        )
    }

    @Test func theCoveredHeightIsTheOverlap() {
        #expect(move(top: 516).coveredHeight == 336)
        #expect(move(top: 852).coveredHeight == 0)
        #expect(move(top: 516, page: CGRect(x: 0, y: 0, width: 393, height: 780)).coveredHeight == 264)
        #expect(move(top: 200, height: 336).coveredHeight == 0)
        #expect(KeyboardMove(keyboardFrame: .zero, pageFrame: page, duration: 0).coveredHeight == 0)
    }

    @Test func aPageHearsNothingUntilItTakesOver() {
        var session = ShellSession.connected()
        #expect(session.keyboardMoved(move(top: 516)) == [])
        #expect(!session.pageOwnsKeyboard)
        #expect(session.say(.keyboardOwned).effects == [.send(.keyboardChanged(height: 336, durationMs: 0))])
        #expect(session.pageOwnsKeyboard)
        #expect(session.keyboardMoved(move(top: 852)) == [.send(.keyboardChanged(height: 0, durationMs: 250))])
    }

    @Test func aRepeatedReadingIsSentOnce() {
        var session = ShellSession.connected()
        _ = session.say(.keyboardOwned)
        #expect(session.keyboardMoved(move(top: 516)).count == 1)
        #expect(session.keyboardMoved(move(top: 516)).isEmpty)
    }

    @Test func aNewPageStartsWithWebKitsKeyboard() {
        var session = ShellSession.connected()
        _ = session.say(.keyboardOwned)
        session.loadPage(at: home)
        #expect(!session.pageOwnsKeyboard)
    }
}
