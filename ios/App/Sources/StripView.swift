import ShellCore
import UIKit

/// The bar under the page that names the server and offers **Change server**.
final class StripView: UIView {
    private let server = Style.label(size: 11, color: Palette.secondaryText)
    private let finishPairing = Style.label("Finish pairing on this page.", size: 11, color: Palette.secondaryText)

    init(changeServer: @escaping () -> Void) {
        super.init(frame: .zero)
        backgroundColor = Palette.raised
        let line = UIView()
        line.backgroundColor = Palette.border
        let words = UIStackView(arrangedSubviews: [server, finishPairing])
        words.axis = .vertical
        let button = Style.button("Change server", .small, action: changeServer)
        button.setContentHuggingPriority(.required, for: .horizontal)
        button.setContentCompressionResistancePriority(.required, for: .horizontal)
        let row = UIStackView(arrangedSubviews: [words, button])
        row.alignment = .center
        row.spacing = 10
        for view in [line, row] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        // On a phone without a home indicator the safe area ends at the edge.
        let aboveHomeIndicator = row.bottomAnchor.constraint(equalTo: safeAreaLayoutGuide.bottomAnchor)
        aboveHomeIndicator.priority = .defaultHigh
        NSLayoutConstraint.activate([
            line.topAnchor.constraint(equalTo: topAnchor),
            line.leadingAnchor.constraint(equalTo: leadingAnchor),
            line.trailingAnchor.constraint(equalTo: trailingAnchor),
            line.heightAnchor.constraint(equalToConstant: 1),
            row.topAnchor.constraint(equalTo: topAnchor, constant: 12),
            row.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor, constant: 16),
            row.trailingAnchor.constraint(equalTo: safeAreaLayoutGuide.trailingAnchor, constant: -16),
            row.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -12),
            aboveHomeIndicator,
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    func show(_ strip: NativeStrip) {
        server.text = strip.server
        finishPairing.isHidden = !strip.finishPairingOnPage
    }
}
