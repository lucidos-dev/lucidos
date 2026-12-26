import ShellCore
import UIKit

/// A native screen: one column in the middle, above the keyboard.
class ScreenView: UIView {
    let column = UIStackView()

    init(title: String) {
        super.init(frame: .zero)
        backgroundColor = Palette.background
        let scroll = UIScrollView()
        let middle = UIView()
        scroll.keyboardDismissMode = .interactive
        scroll.translatesAutoresizingMaskIntoConstraints = false
        middle.translatesAutoresizingMaskIntoConstraints = false
        column.translatesAutoresizingMaskIntoConstraints = false
        column.axis = .vertical
        addSubview(scroll)
        scroll.addSubview(middle)
        middle.addSubview(column)
        NSLayoutConstraint.activate([
            scroll.topAnchor.constraint(equalTo: safeAreaLayoutGuide.topAnchor),
            scroll.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: safeAreaLayoutGuide.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: keyboardLayoutGuide.topAnchor),
            middle.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            middle.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            middle.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            middle.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            middle.widthAnchor.constraint(equalTo: scroll.frameLayoutGuide.widthAnchor),
            middle.heightAnchor.constraint(greaterThanOrEqualTo: scroll.frameLayoutGuide.heightAnchor),
            column.centerYAnchor.constraint(equalTo: middle.centerYAnchor),
            column.topAnchor.constraint(greaterThanOrEqualTo: middle.topAnchor, constant: 24),
            column.leadingAnchor.constraint(equalTo: middle.leadingAnchor, constant: 24),
            column.trailingAnchor.constraint(equalTo: middle.trailingAnchor, constant: -24),
        ])
        let heading = Style.label(title, size: 18, weight: .bold, color: Palette.text)
        heading.accessibilityTraits = .header
        add(heading, gap: 8)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    func add(_ view: UIView, gap: CGFloat) {
        column.addArrangedSubview(view)
        column.setCustomSpacing(gap, after: view)
    }

    enum Words {
        case plain(String)
        case server(String)
    }

    func addText(_ words: [Words]) {
        let text = NSMutableAttributedString()
        for part in words {
            switch part {
            case .plain(let words):
                text.append(NSAttributedString(string: words, attributes: [
                    .font: Style.font(13), .foregroundColor: Palette.secondaryText,
                ]))
            case .server(let name):
                text.append(NSAttributedString(string: name, attributes: [
                    .font: Style.font(13, .semibold), .foregroundColor: Palette.text,
                ]))
            }
        }
        let lines = NSMutableParagraphStyle()
        lines.lineSpacing = 4
        text.addAttribute(.paragraphStyle, value: lines, range: NSRange(location: 0, length: text.length))
        let label = Style.label(size: 13, color: Palette.secondaryText)
        label.attributedText = text
        add(label, gap: 18)
    }
}

/// The screens that offer a way on when the server did not open.
final class MessageView: ScreenView {
    struct Actions {
        let retry: () -> Void
        let accept: () -> Void
        let changeServer: () -> Void
    }

    static func unreachable(_ server: ServerOrigin, _ actions: Actions) -> MessageView {
        let view = MessageView(title: "Can't reach Lucidos")
        view.addText([
            .server(server.label),
            .plain(" did not answer. Check that the machine is awake and that this iPhone is on the same VPN."),
        ])
        view.add(Style.button("Try again", .primary, action: actions.retry), gap: 10)
        view.add(Style.button("Connect to another server", .secondary, action: actions.changeServer), gap: 0)
        return view
    }

    static func notLucidos(_ server: ServerOrigin, _ actions: Actions) -> MessageView {
        let view = MessageView(title: "That isn't Lucidos")
        view.addText([
            .server(server.label),
            .plain(" answered, but it is not a Lucidos server. Check the address and its port."),
        ])
        view.add(Style.button("Connect to another server", .primary, action: actions.changeServer), gap: 0)
        return view
    }

    static func confirm(from old: ServerOrigin, to new: ServerOrigin, _ actions: Actions) -> MessageView {
        // Without the scheme, a move away from https would not show.
        let losesHttps = old.scheme == .https && new.scheme == .http
        let view = MessageView(title: "Use this address?")
        view.addText([
            .server(losesHttps ? old.description : old.label),
            .plain(" sent this iPhone to "),
            .server(losesHttps ? new.description : new.label),
            .plain(". Continue only if that is your machine."),
        ])
        view.add(Style.button("Use this address", .primary, action: actions.accept), gap: 10)
        view.add(Style.button("Connect to another server", .secondary, action: actions.changeServer), gap: 0)
        return view
    }
}
