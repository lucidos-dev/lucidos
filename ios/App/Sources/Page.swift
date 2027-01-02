import ShellCore
import UIKit
import WebKit

/// What a page tells the shell. The shell decides everything.
@MainActor
protocol PageHost: AnyObject {
    func page(_ page: Page, asksToOpen navigation: Navigation, answer: (NavigationVerdict) -> Void)
    func pageStartedLoading(_ page: Page)
    func page(_ page: Page, committed url: URL)
    func page(_ page: Page, finishedAs answer: PageAnswer)
    func page(_ page: Page, failedAndWasCancelled wasCancelled: Bool)
    func page(_ page: Page, started download: WKDownload)
    func pageProcessDied(_ page: Page)
    func pageColorChanged(_ page: Page)
}

/// One web view and its loads.
@MainActor
final class Page: NSObject {
    let webView: WKWebView
    /// False once `stopFollowingKeyboard` took the web view off the keyboard.
    private(set) var webViewFollowsKeyboard = true
    /// True while the page places itself above the keyboard.
    var isPinned = false

    private weak var host: (any PageHost)?
    private var newestLoad: WKNavigation?
    private var newestResponse: HTTPURLResponse?
    private var pageResponse: HTTPURLResponse?
    private var commits = 0
    private var colorWatch: NSKeyValueObservation?

    init(configuration: WKWebViewConfiguration, host: any PageHost) {
        webView = WKWebView(frame: .zero, configuration: configuration)
        self.host = host
        super.init()
        webView.navigationDelegate = self
        webView.scrollView.delegate = self
        #if DEBUG
        webView.isInspectable = true
        #endif
        colorWatch = webView.observe(\.themeColor) { [weak self] _, _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.host?.pageColorChanged(self)
            }
        }
    }

    func load(_ url: URL) {
        // A server behind a sleeping VPN never answers. The default wait of 60
        // seconds would leave the user before an empty screen.
        webView.load(URLRequest(url: url, timeoutInterval: 20))
    }

    /// Unloads the document, so nothing of it runs on even if WebKit still
    /// holds the web view for a moment.
    func close() {
        host = nil
        colorWatch = nil
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.scrollView.delegate = nil
        webView.stopLoading()
        webView.configuration.userContentController.removeAllScriptMessageHandlers()
        webView.loadHTMLString("", baseURL: nil)
        webView.removeFromSuperview()
    }

    /// Sends the message to the main frame, as the `detail` of the bridge's
    /// window event.
    func send(_ message: ShellMessage) {
        webView.callAsyncJavaScript(
            "window.dispatchEvent(new CustomEvent(name, { detail }))",
            arguments: ["name": Bridge.event, "detail": message.body],
            in: nil,
            in: .page,
            completionHandler: nil
        )
    }

    func endMicrophoneCapture() {
        webView.setMicrophoneCaptureState(.none, completionHandler: nil)
    }

    /// A web view hears about the keyboard through these notifications. Taking it
    /// off them is the only public way to stop it, and nothing puts it back.
    private static let keyboardNotifications = [
        UIResponder.keyboardWillShowNotification,
        UIResponder.keyboardDidShowNotification,
        UIResponder.keyboardWillHideNotification,
        UIResponder.keyboardWillChangeFrameNotification,
        UIResponder.keyboardDidChangeFrameNotification,
    ]

    /// INVARIANT: call this only while the keyboard is down. The web view would
    /// otherwise keep the space it had left for the keys.
    func stopFollowingKeyboard() {
        guard webViewFollowsKeyboard else { return }
        webViewFollowsKeyboard = false
        for name in Self.keyboardNotifications {
            NotificationCenter.default.removeObserver(webView, name: name, object: nil)
        }
    }
}

extension Page: UIScrollViewDelegate {
    /// WebKit scrolls to a focused field by itself.
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        if isPinned, scrollView.contentOffset != .zero { scrollView.contentOffset = .zero }
    }
}

// MARK: Loads

extension Page: WKNavigationDelegate {
    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
    ) {
        let target = navigationAction.targetFrame
        let isDownload = navigationAction.shouldPerformDownload
        // No target means a new window. WebKit asks `PageUI` for that one next.
        if target == nil, !isDownload { return decisionHandler(.allow) }
        guard let host, let url = navigationAction.request.url else { return decisionHandler(.cancel) }
        let navigation = Navigation(url: url, isMainFrame: target?.isMainFrame ?? true, isDownload: isDownload)
        host.page(self, asksToOpen: navigation) { verdict in
            switch verdict {
            case .allow: decisionHandler(.allow)
            case .cancel: decisionHandler(.cancel)
            case .download: decisionHandler(.download)
            }
        }
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void
    ) {
        let answer = navigationResponse.response as? HTTPURLResponse
        let disposition = answer?.value(forHTTPHeaderField: "Content-Disposition")?.lowercased() ?? ""
        guard !navigationResponse.canShowMIMEType || disposition.hasPrefix("attachment") else {
            if navigationResponse.isForMainFrame { newestResponse = answer }
            return decisionHandler(.allow)
        }
        guard let host, let url = navigationResponse.response.url else { return decisionHandler(.cancel) }
        let file = Navigation(url: url, isMainFrame: navigationResponse.isForMainFrame, isDownload: true)
        host.page(self, asksToOpen: file) { verdict in
            switch verdict {
            case .allow: decisionHandler(.allow)
            case .cancel: decisionHandler(.cancel)
            case .download: decisionHandler(.download)
            }
        }
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        newestLoad = navigation
        newestResponse = nil
        host?.pageStartedLoading(self)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        commits += 1
        pageResponse = newestResponse
        guard let url = webView.url else { return }
        host?.page(self, committed: url)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let finished = commits
        webView.evaluateJavaScript(
            "document.querySelector('meta[name=\"lucidos-build-id\"]') !== null",
            in: nil,
            in: .defaultClient
        ) { [weak self] result in
            // The answer is about a page that another one may have replaced.
            guard let self, commits == finished, case .success(let found) = result else { return }
            host?.page(self, finishedAs: found as? Bool == true ? .lucidos : untaggedAnswer)
        }
    }

    private var untaggedAnswer: PageAnswer {
        pageResponse?.value(forHTTPHeaderField: PageAnswer.startupHeader) == nil
            ? .other(status: pageResponse?.statusCode) : .startup
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error) {
        failed(navigation, error)
    }

    func webView(
        _ webView: WKWebView,
        didFailProvisionalNavigation navigation: WKNavigation!,
        withError error: any Error
    ) {
        failed(navigation, error)
    }

    /// A page that a newer load replaces also reports a failure. That one says
    /// nothing about the newer load.
    private func failed(_ navigation: WKNavigation?, _ error: any Error) {
        guard navigation == nil || navigation === newestLoad else { return }
        host?.page(self, failedAndWasCancelled: Self.isCancellation(error as NSError))
    }

    /// WebKit's own code 102 means that a policy answer stopped the load, as it
    /// does when a file downloads. Apple's documentation does not name it.
    private static func isCancellation(_ error: NSError) -> Bool {
        switch error.domain {
        case NSURLErrorDomain: error.code == NSURLErrorCancelled
        case "WebKitErrorDomain": error.code == 102
        default: false
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        host?.pageProcessDied(self)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        host?.page(self, started: download)
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        host?.page(self, started: download)
    }
}
