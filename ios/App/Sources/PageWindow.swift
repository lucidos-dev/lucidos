import UIKit
import WebKit

/// A second page of the same server, over the first one. It shares the cookies
/// and has no bridge.
final class PageWindow: UIViewController {
    let page: Page
    /// A window the shell never shows loads nothing. It lets the page that asked
    /// see a window, while the address opens in Safari.
    private(set) var isOpen = false
    /// False until a page shows, as when the address was a download.
    var hasContent = false
    private let closed: (PageWindow) -> Void

    /// WebKit loads the address by itself, into a web view made with exactly this
    /// configuration.
    init(configuration: WKWebViewConfiguration, host: any PageHost, closed: @escaping (PageWindow) -> Void) {
        configuration.userContentController = PageScripts.withoutBridge()
        page = Page(configuration: configuration, host: host)
        self.closed = closed
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    func open(over front: UIViewController) {
        isOpen = true
        navigationItem.rightBarButtonItem = UIBarButtonItem(
            systemItem: .done,
            primaryAction: UIAction { [weak self] _ in self?.dismiss(animated: true) }
        )
        front.present(UINavigationController(rootViewController: self), animated: true)
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        let webView = page.webView
        webView.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(webView)
        NSLayoutConstraint.activate([
            webView.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            webView.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            webView.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            webView.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if navigationController?.isBeingDismissed ?? true { closed(self) }
    }
}
