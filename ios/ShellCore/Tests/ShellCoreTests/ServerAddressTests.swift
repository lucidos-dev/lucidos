import Foundation
import Testing
@testable import ShellCore

@Suite struct ServerAddressTests {
    @Test(arguments: [
        ("https://mymac.example.ts.net", "https://mymac.example.ts.net"),
        ("  https://MyMac.example.ts.net/some/page?x=1  ", "https://mymac.example.ts.net"),
        ("https://mymac.example.ts.net:443", "https://mymac.example.ts.net"),
        ("https://mymac.example.ts.net:5252", "https://mymac.example.ts.net:5252"),
        ("http://192.168.1.20:5252", "http://192.168.1.20:5252"),
        ("http://192.168.1.20:80/", "http://192.168.1.20"),
        ("http://[fd7a:115c::1]:5252", "http://[fd7a:115c::1]:5252"),
        ("mymac.example.ts.net:5252", "https://mymac.example.ts.net:5252"),
        ("192.168.1.20:5252", "http://192.168.1.20:5252"),
        ("mymac.local:5252", "http://mymac.local:5252"),
        ("mymac:5252", "http://mymac:5252"),
    ])
    func readsAnAddress(text: String, expected: String) {
        #expect(ServerAddress(text)?.origin.description == expected)
    }

    @Test(arguments: [
        "", "   ", "hello there", "https://", "ftp://mymac.example.ts.net", "javascript:alert(1)",
        "mailto:me@example.com", "https://me:pw@mymac.example.ts.net", "https://mymac.example.ts.net:99999",
    ])
    func refusesWhatIsNotAWebAddress(text: String) {
        #expect(ServerAddress(text) == nil)
    }

    @Test(arguments: [
        link,
        "\(home)/~/?pair=\(secretText)",
        "\(home)/~/?pair=other#pair=\(secretText)",
        "\(home)/~/#a=b&pair=\(secretText)",
    ])
    func takesTheSecretOutOfALink(text: String) throws {
        let address = try #require(ServerAddress(text))
        #expect(address.secret?.value == secretText)
        #expect(address.origin.startURL?.absoluteString == "\(home)/~/")
    }

    @Test(arguments: [home, "\(home)/~/#pair=", "\(home)/~/#pairs=x"])
    func anAddressWithoutASecretHasNone(text: String) throws {
        #expect(try #require(ServerAddress(text)).secret == nil)
    }

    @Test func aSecretNeverPrints() throws {
        let address = try #require(ServerAddress(link))
        #expect(!"\(address)".contains(secretText))
        #expect(!String(reflecting: address).contains(secretText))
        #expect(!"\(ShellReply.pairingSecret(address.secret))".contains(secretText))
    }

    @Test func anOriginReadsBackWhatItSaved() {
        for text in [home, "http://192.168.1.20:5252", "http://[fd7a:115c::1]:5252"] {
            #expect(ServerOrigin(text)?.description == text)
        }
    }

    @Test func webKitsFrameOriginMatchesTheAddress() {
        #expect(ServerOrigin(scheme: "https", host: "mymac.example.ts.net", port: 0) == origin(home))
        #expect(ServerOrigin(scheme: "https", host: "mymac.example.ts.net", port: 443) == origin(home))
        #expect(ServerOrigin(scheme: "http", host: "[fd7a:115c::1]", port: 5252) == origin("http://[fd7a:115c::1]:5252"))
        #expect(ServerOrigin(scheme: "", host: "", port: 0) == nil)
    }

    @Test func theWebBuildUsesTheSameNames() throws {
        let constants = try repoText("crates/lucidos-app/src/generated/gateway-constants.ts")
        #expect(constants.contains("export const PAIR_PARAM = \"\(ServerAddress.pairParam)\";"))
        #expect(constants.contains("export const SIGIL = \"\(ServerOrigin.startPath.dropFirst().dropLast())\";"))
        let proxy = try repoText("crates/lucidos-gateway/src/proxy.rs")
        #expect(proxy.contains("\"\(PageAnswer.startupHeader)\""))
        let links = try repoText("packages/lucidos-sdk/src/externalLinks.ts")
        #expect(links.contains("SAFARI_SCHEME_PREFIX = '\(ShellSession.safariPrefix)'"))
    }
}
