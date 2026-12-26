import ShellCore
import UIKit
import WebKit

@MainActor
protocol PageUIHost: AnyObject {
    var frontViewController: UIViewController { get }
    /// The window for a page that asked for one, or nil to refuse it.
    func openWindow(_ url: URL, configuration: WKWebViewConfiguration) -> WKWebView?
    func windowClosedItself(_ webView: WKWebView)
    func mayAskForCapture(_ kind: CaptureKind, by sender: FrameSender, in webView: WKWebView) -> Bool
}

extension FrameSender {
    @MainActor init(_ frame: WKFrameInfo) {
        let origin = frame.securityOrigin
        self.init(
            isMainFrame: frame.isMainFrame,
            origin: ServerOrigin(scheme: origin.protocol, host: origin.host, port: origin.port)
        )
    }
}

/// New windows, captures and script dialogs, for every web view of the shell.
@MainActor
final class PageUI: NSObject, WKUIDelegate {
    weak var host: (any PageUIHost)?
    /// Answers the open dialog as if the user dismissed it.
    private var dismissDialog: (() -> Void)?

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        guard let url = navigationAction.request.url else { return nil }
        return host?.openWindow(url, configuration: configuration)
    }

    func webViewDidClose(_ webView: WKWebView) {
        host?.windowClosedItself(webView)
    }

    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping @MainActor @Sendable (WKPermissionDecision) -> Void
    ) {
        let kind: CaptureKind
        switch type {
        case .camera: kind = .camera
        case .microphone: kind = .microphone
        case .cameraAndMicrophone: kind = .cameraAndMicrophone
        @unknown default: return decisionHandler(.deny)
        }
        let mayAsk = host?.mayAskForCapture(kind, by: FrameSender(frame), in: webView) ?? false
        decisionHandler(mayAsk ? .prompt : .deny)
    }

    // MARK: Dialogs

    func webView(
        _ webView: WKWebView,
        runJavaScriptAlertPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping @MainActor @Sendable () -> Void
    ) {
        let dialog = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        present(dialog, cancel: nil, confirmed: completionHandler, dismissed: completionHandler)
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptConfirmPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping @MainActor @Sendable (Bool) -> Void
    ) {
        let dialog = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        present(dialog, cancel: "Cancel", confirmed: { completionHandler(true) }, dismissed: { completionHandler(false) })
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptTextInputPanelWithPrompt prompt: String,
        defaultText: String?,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping @MainActor @Sendable (String?) -> Void
    ) {
        let dialog = UIAlertController(title: nil, message: prompt, preferredStyle: .alert)
        dialog.addTextField { $0.text = defaultText }
        present(
            dialog,
            cancel: "Cancel",
            confirmed: { [weak dialog] in completionHandler(dialog?.textFields?.first?.text ?? "") },
            dismissed: { completionHandler(nil) }
        )
    }

    /// INVARIANT: every dialog gets exactly one answer. WebKit raises an
    /// exception when it gets none, and the page's scripts wait for it.
    private func present(
        _ dialog: UIAlertController,
        cancel: String?,
        confirmed: @escaping () -> Void,
        dismissed: @escaping () -> Void
    ) {
        dismissOpenDialog()
        dismissDialog = dismissed
        if let cancel {
            dialog.addAction(UIAlertAction(title: cancel, style: .cancel) { [weak self] _ in self?.dismissOpenDialog() })
        }
        dialog.addAction(UIAlertAction(title: "OK", style: .default) { [weak self] _ in
            guard let self, dismissDialog != nil else { return }
            dismissDialog = nil
            confirmed()
        })
        host?.frontViewController.present(dialog, animated: true)
        if dialog.presentingViewController == nil { dismissOpenDialog() }
    }

    /// Call this before the shell takes a page or its window away.
    func dismissOpenDialog() {
        let dismiss = dismissDialog
        dismissDialog = nil
        dismiss?()
    }
}
