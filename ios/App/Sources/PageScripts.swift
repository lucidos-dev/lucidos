import ShellCore
import WebKit

@MainActor
enum PageScripts {
    /// Every web build reads this flag as "installed app". It runs before the
    /// page's own scripts, and never in an app's frame.
    private static let standalone = """
    Object.defineProperty(navigator, 'standalone', { value: true, configurable: true });
    """

    static func withoutBridge() -> WKUserContentController {
        let content = WKUserContentController()
        content.addUserScript(
            WKUserScript(source: standalone, injectionTime: .atDocumentStart, forMainFrameOnly: true, in: .page)
        )
        return content
    }

    static func withBridge(_ bridge: PageBridge) -> WKUserContentController {
        let content = withoutBridge()
        content.addScriptMessageHandler(bridge, contentWorld: .page, name: Bridge.handler)
        return content
    }
}

/// Hands each page message to the shell and returns its answer. WebKit keeps
/// this object alive, so it must not hold the shell.
@MainActor
final class PageBridge: NSObject, WKScriptMessageHandlerWithReply {
    typealias Receiver = @MainActor (PageMessage, FrameSender) -> ShellReply
    private let receive: Receiver

    init(receive: @escaping Receiver) {
        self.receive = receive
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping @MainActor @Sendable (Any?, String?) -> Void
    ) {
        let reply = receive(PageMessage(body: message.body), FrameSender(message.frameInfo))
        replyHandler(reply.body, nil)
    }
}
