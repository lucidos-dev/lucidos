import Foundation
import Testing
@testable import ShellCore

@Suite struct ConnectionTests {
    let start = url("\(home)/~/")

    @Test func aFirstLaunchAsksForAServer() {
        var session = ShellSession(saved: nil)
        #expect(session.launch() == [])
        #expect(session.screen == .connect(address: "", invalid: false))
        #expect(session.strip == nil)
    }

    @Test func aLaterLaunchOpensTheSavedServer() {
        var session = ShellSession(saved: origin(home))
        #expect(session.launch() == [.load(start)])
        #expect(session.loadPage(at: "\(home)/~/") == [])
        #expect(session.screen == .web)
    }

    @Test func aBadAddressStaysInTheField() {
        var session = ShellSession(saved: nil)
        #expect(session.connect(to: "not an address") == [])
        #expect(session.screen == .connect(address: "not an address", invalid: true))
    }

    @Test(arguments: [link, home]) func aServerIsSavedOnceItsPageIsLucidos(text: String) {
        var session = ShellSession(saved: nil)
        #expect(session.connect(to: text) == [.load(start)])
        #expect(session.loadPage(at: "\(home)/~/") == [.save(origin(home))])
    }

    @Test func somethingElseIsNotSaved() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: home)
        #expect(session.loadPage(at: home, .other(status: 200)) == [.clearPage])
        #expect(session.screen == .notLucidos(origin(home)))
    }

    @Test func aFailingProxyReadsAsUnreachable() {
        var session = ShellSession(saved: origin(home))
        _ = session.launch()
        #expect(session.loadPage(at: home, .other(status: 502)) == [.clearPage])
        #expect(session.screen == .unreachable(origin(home)))
    }

    @Test(arguments: [nil, origin(home)]) func aStartingWorkspaceStaysOnScreen(saved: ServerOrigin?) {
        var session = ShellSession(saved: saved)
        _ = session.connect(to: link)
        #expect(session.loadPage(at: "\(home)/work/", .startup) == [])
        #expect(session.screen == .web)
        #expect(session.strip == NativeStrip(server: "mymac.example.ts.net", finishPairingOnPage: false))
        #expect(session.loadPage(at: "\(home)/work/") == (saved == nil ? [.save(origin(home))] : []))
    }

    @Test func aRawFileFromTheServerIsNotAWrongServer() {
        var session = ShellSession.connected()
        #expect(session.loadPage(at: "\(home)/notes.txt", .other(status: 200)) == [])
        #expect(session.screen == .web)
        #expect(session.strip != nil)
    }

    @Test func noAnswerOffersTryAgain() {
        var session = ShellSession(saved: origin(home))
        _ = session.launch()
        #expect(session.loadFailed(wasCancelled: true) == [])
        #expect(session.screen == .web)
        #expect(session.loadFailed(wasCancelled: false) == [.clearPage])
        #expect(session.screen == .unreachable(origin(home)))
        #expect(session.retry() == [.load(start)])
        #expect(session.screen == .web)
    }

    // MARK: Redirects

    static let moves = [
        ("http://100.101.102.103:5252", home),
        ("http://mymac.example.ts.net:5252", "https://other.example.ts.net"),
        (home, "https://other.example.ts.net"),
        (home, "http://mymac.example.ts.net"),
        (home, "\(home):8443"),
        ("http://mymac.local:5252", "http://mymac.local:8080"),
    ]

    @Test(arguments: moves, [true, false])
    func aMoveToAnotherServerAsksFirst(move: (from: String, to: String), firstConnection: Bool) {
        var session = ShellSession(saved: firstConnection ? nil : origin(move.from))
        _ = firstConnection ? session.connect(to: move.from) : session.launch()
        session.loadStarted()
        let answer = session.follow("\(move.to)/~/")
        #expect(answer.verdict == .cancel)
        #expect(answer.effects == [.clearPage])
        #expect(session.screen == .confirmServer(from: origin(move.from), to: origin(move.to)))
        #expect(session.say(.pageReady, from: move.to).reply == .refused)

        #expect(session.acceptServer() == [.load(url("\(move.to)/~/"))])
        #expect(session.say(.pageReady, from: move.from).reply == .refused)
        #expect(session.loadPage(at: "\(move.to)/~/") == [.save(origin(move.to))])
        #expect(session.say(.pageReady, from: move.to).reply == .shellReady(server: origin(move.to)))
    }

    @Test(arguments: [true, false]) func httpsOnTheSameHostPassesUnasked(firstConnection: Bool) {
        let old = "http://mymac.example.ts.net:5252"
        let new = "https://mymac.example.ts.net:5252"
        var session = ShellSession(saved: firstConnection ? nil : origin(old))
        _ = firstConnection ? session.connect(to: old) : session.launch()
        session.loadStarted()
        let answer = session.follow("\(new)/~/")
        #expect(answer.verdict == .allow)
        #expect(answer.effects == [])
        #expect(session.loadPage(at: "\(new)/~/") == [.save(origin(new))])
    }

    @Test func aBuildTagAloneMovesNothing() {
        var session = ShellSession(saved: origin(home))
        _ = session.launch()
        #expect(session.loadPage(at: "https://foreign.example.com/") == [])
        #expect(session.say(.pageReady, from: "https://foreign.example.com").reply == .refused)
    }

    @Test func aRefusedMoveGoesBackToTheStart() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: link)
        session.loadStarted()
        _ = session.follow("https://foreign.example.com/")
        #expect(session.changeServer() == [.clearPage, .forget])
        #expect(session.screen == .connect(address: home, invalid: false))
        #expect(session.acceptServer() == [])
    }

    // MARK: Links

    @Test(arguments: [
        ("https://example.com/page", "https://example.com/page"),
        ("x-safari-https://example.com/page", "https://example.com/page"),
        ("mailto:me@example.com", "mailto:me@example.com"),
        ("tel:+4712345678", "tel:+4712345678"),
    ])
    func aLinkOutLeavesTheApp(link: String, opens: String) {
        var session = ShellSession.connected()
        let answer = session.follow(link)
        #expect(answer.verdict == .cancel)
        #expect(answer.effects == [.openOutside(url(opens))])
        #expect(session.openWindow(url(link)) == [.openOutside(url(opens))])
    }

    @Test(arguments: ["about:blank", "file:///etc/hosts", "x-safari-tel:1", "lucidos://thread/1"])
    func anyOtherSchemeGoesNowhere(link: String) {
        var session = ShellSession.connected()
        let answer = session.follow(link)
        #expect(answer.verdict == .cancel)
        #expect(answer.effects == [])
        #expect(session.openWindow(url(link)) == [])
    }

    @Test func aHashChangeIsNotALoad() {
        var session = ShellSession.connected()
        #expect(session.follow("\(home)/~/#top").verdict == .allow)
        #expect(session.follow("https://example.com/").effects == [.openOutside(url("https://example.com/"))])
    }

    @Test func aNewWindowOfTheServerOpensOverThePage() {
        let session = ShellSession.connected()
        #expect(session.openWindow(url("\(home)/file.pdf")) == [.openSheet(url("\(home)/file.pdf"))])
    }

    @Test func framesLoadWhatTheyLike() {
        var session = ShellSession.connected()
        let frame = Navigation(url: url("https://example.com/embed"), isMainFrame: false)
        #expect(session.decide(frame).verdict == .allow)
    }

    @Test(arguments: [
        ("\(home)/file.pdf", NavigationVerdict.download),
        ("blob:\(home)/1234", .download),
        ("data:text/plain,hi", .download),
        ("blob:https://foreign.example.com/1234", .cancel),
        ("https://foreign.example.com/file.pdf", .cancel),
    ])
    func onlyTheServersOwnFilesDownload(address: String, verdict: NavigationVerdict) {
        var session = ShellSession.connected()
        let file = Navigation(url: url(address), isMainFrame: true, isDownload: true)
        #expect(session.decide(file).verdict == verdict)
    }

    /// An app's frame has an opaque origin, which its blob address shows.
    @Test func aFrameOfTheServersPageDownloads() {
        var session = ShellSession(saved: nil)
        let file = Navigation(url: url("blob:null/1234"), isMainFrame: false, isDownload: true)
        _ = session.connect(to: home)
        #expect(session.decide(file).verdict == .cancel)
        session.loadPage(at: home)
        #expect(session.decide(file).verdict == .download)
        #expect(session.decideInWindow(file).verdict == .download)
        _ = session.changeServer()
        #expect(session.decide(file).verdict == .cancel)
    }

    @Test(arguments: [
        ("\(home)/other", false, NavigationVerdict.allow, [Effect]()),
        ("\(home)/file.pdf", true, .download, []),
        ("https://foreign.example.com/file.pdf", true, .cancel, []),
        ("https://foreign.example.com/", false, .cancel, [.openOutside(url("https://foreign.example.com/"))]),
        ("mailto:me@example.com", false, .cancel, [.openOutside(url("mailto:me@example.com"))]),
    ])
    func aWindowStaysOnTheServer(address: String, isDownload: Bool, verdict: NavigationVerdict, effects: [Effect]) {
        let session = ShellSession.connected()
        let answer = session.decideInWindow(Navigation(url: url(address), isMainFrame: true, isDownload: isDownload))
        #expect(answer.verdict == verdict)
        #expect(answer.effects == effects)
    }

    // MARK: The way out

    @Test func theStripStaysUntilThePageDrawsItsOwnControl() {
        var session = ShellSession(saved: nil)
        _ = session.connect(to: home)
        #expect(session.strip == NativeStrip(server: "mymac.example.ts.net", finishPairingOnPage: false))
        session.loadPage(at: home)
        _ = session.say(.pageReady)
        #expect(session.strip != nil)
        _ = session.say(.changeServerShown(true))
        #expect(session.strip == nil)
        _ = session.say(.changeServerShown(false))
        #expect(session.strip != nil)
        _ = session.say(.changeServerShown(true))
        session.loadPage(at: home)
        #expect(session.strip != nil)
    }

    @Test func onlyAScanOnAnOlderPageAsksToFinishThere() {
        var older = ShellSession(saved: nil)
        _ = older.connect(to: link)
        #expect(older.strip?.finishPairingOnPage == false)
        older.loadPage(at: home)
        #expect(older.strip?.finishPairingOnPage == true)
        _ = older.say(.pageReady)
        #expect(older.strip?.finishPairingOnPage == false)

        #expect(ShellSession.connected().strip?.finishPairingOnPage == false)
    }

    @Test func changingServerForgetsEverything() {
        var session = ShellSession.connected()
        _ = session.say(.callStarted)
        let answer = session.say(.changeServerRequested)
        #expect(answer.reply == .accepted)
        #expect(answer.effects == [.endCallAudio, .clearPage, .forget])
        #expect(session.launch() == [])
        #expect(session.say(.pageReady).reply == .refused)
    }

    @Test func aDeadPageLoadsAgain() {
        var session = ShellSession.connected()
        _ = session.say(.callStarted)
        #expect(session.pageProcessDied() == [.endCallAudio, .load(start)])
    }
}
