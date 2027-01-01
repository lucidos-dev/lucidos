import UIKit

/// The web app's colours, from `crates/lucidos-app/src/styles/global/base.css`.
enum Palette {
    static let background = color(light: 0xFFFFFF, dark: 0x07172E)
    static let raised = color(light: 0xF6F8FA, dark: 0x0D2244)
    static let border = color(light: 0xD0D7DE, dark: 0x2C456A)
    static let text = color(light: 0x1F2328, dark: 0xE6EDF3)
    static let secondaryText = color(light: 0x656D76, dark: 0x8B949E)
    static let mutedText = color(light: 0x8B949E, dark: 0x6E7681)
    static let action = color(light: 0x0969DA, dark: 0x1774E1)
    static let error = color(light: 0xCF222E, dark: 0xF85149)

    private static func color(light: UInt32, dark: UInt32) -> UIColor {
        UIColor { $0.userInterfaceStyle == .dark ? rgb(dark) : rgb(light) }
    }

    private static func rgb(_ hex: UInt32) -> UIColor {
        UIColor(
            red: CGFloat(hex >> 16 & 0xFF) / 255,
            green: CGFloat(hex >> 8 & 0xFF) / 255,
            blue: CGFloat(hex & 0xFF) / 255,
            alpha: 1
        )
    }
}

@MainActor
enum Style {
    static let cornerRadius: CGFloat = 8

    /// Grows with the text size the user picked in iOS.
    static func font(_ size: CGFloat, _ weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics.default.scaledFont(for: .monospacedSystemFont(ofSize: size, weight: weight))
    }

    static func label(_ text: String = "", size: CGFloat, weight: UIFont.Weight = .regular, color: UIColor) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = font(size, weight)
        label.textColor = color
        label.numberOfLines = 0
        label.adjustsFontForContentSizeCategory = true
        return label
    }

    enum ButtonKind {
        case primary, secondary, small
    }

    static func button(_ title: String, _ kind: ButtonKind, action: @escaping () -> Void) -> UIButton {
        var look = UIButton.Configuration.filled()
        let isPrimary = kind == .primary
        let isSmall = kind == .small
        look.attributedTitle = AttributedString(
            title, attributes: AttributeContainer([.font: font(isSmall ? 12 : 14, .semibold)])
        )
        look.baseForegroundColor = isPrimary ? .white : Palette.text
        look.baseBackgroundColor = isPrimary ? Palette.action : Palette.background
        look.cornerStyle = .fixed
        look.background.cornerRadius = cornerRadius
        look.background.strokeColor = isPrimary ? .clear : Palette.border
        look.background.strokeWidth = isPrimary ? 0 : 1
        look.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 10, bottom: 0, trailing: 10)
        let button = UIButton(configuration: look, primaryAction: UIAction { _ in action() })
        button.heightAnchor.constraint(greaterThanOrEqualToConstant: isSmall ? 34 : 46).isActive = true
        return button
    }
}

extension UIView {
    /// Adds a child that fills this view.
    func fill(with child: UIView) {
        child.translatesAutoresizingMaskIntoConstraints = false
        addSubview(child)
        NSLayoutConstraint.activate([
            child.topAnchor.constraint(equalTo: topAnchor),
            child.bottomAnchor.constraint(equalTo: bottomAnchor),
            child.leadingAnchor.constraint(equalTo: leadingAnchor),
            child.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
    }
}
