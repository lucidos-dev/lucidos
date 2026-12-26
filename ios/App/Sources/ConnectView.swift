import UIKit

/// The first screen: scan the QR, or type or paste an address.
final class ConnectView: ScreenView, UITextFieldDelegate {
    private let connect: (String) -> Void
    private let address = AddressField()
    private let refusal = Style.label("That is not a web address.", size: 12, color: Palette.error)
    private let cameraNote = Style.label(size: 12, color: Palette.error)

    init(scan: @escaping () -> Void, connect: @escaping (String) -> Void) {
        self.connect = connect
        super.init(title: "Connect to your Lucidos")
        addText([.plain("On the machine running Lucidos, open Settings → Access and scan the QR.")])
        add(Style.button("Scan the QR", .primary, action: scan), gap: 18)
        cameraNote.isHidden = true
        add(cameraNote, gap: 18)
        let or = Style.label("or type its address", size: 12, color: Palette.mutedText)
        or.textAlignment = .center
        add(or, gap: 14)
        address.delegate = self
        add(address, gap: 10)
        refusal.isHidden = true
        add(refusal, gap: 10)
        add(Style.button("Connect", .secondary) { [weak self] in self?.submit() }, gap: 0)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    func show(address text: String, invalid: Bool) {
        address.text = text
        refusal.isHidden = !invalid
        if invalid { UIAccessibility.post(notification: .announcement, argument: refusal.text) }
    }

    func showCameraNote(_ text: String) {
        cameraNote.text = text
        cameraNote.isHidden = false
        UIAccessibility.post(notification: .announcement, argument: text)
    }

    private func submit() {
        connect(address.text ?? "")
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        submit()
        return false
    }
}

/// Takes a web address or a pasted pairing link. iOS must not learn, correct or
/// suggest what is typed here, because a link holds a pairing secret.
private final class AddressField: UITextField {
    init() {
        super.init(frame: .zero)
        font = Style.font(13)
        adjustsFontForContentSizeCategory = true
        textColor = Palette.text
        backgroundColor = Palette.raised
        attributedPlaceholder = NSAttributedString(
            string: "https://mymac.example.ts.net", attributes: [.foregroundColor: Palette.mutedText]
        )
        accessibilityLabel = "Address"
        keyboardType = .URL
        textContentType = .URL
        returnKeyType = .go
        autocapitalizationType = .none
        autocorrectionType = .no
        spellCheckingType = .no
        clearButtonMode = .whileEditing
        layer.cornerRadius = Style.cornerRadius
        layer.borderWidth = 1
        showBorder()
        heightAnchor.constraint(greaterThanOrEqualToConstant: 46).isActive = true
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    /// A layer colour does not follow dark mode by itself.
    private func showBorder() {
        layer.borderColor = Palette.border.resolvedColor(with: traitCollection).cgColor
    }

    override func traitCollectionDidChange(_ previousTraitCollection: UITraitCollection?) {
        super.traitCollectionDidChange(previousTraitCollection)
        showBorder()
    }

    override func textRect(forBounds bounds: CGRect) -> CGRect {
        super.textRect(forBounds: bounds).insetBy(dx: 12, dy: 0)
    }

    override func editingRect(forBounds bounds: CGRect) -> CGRect {
        super.editingRect(forBounds: bounds).insetBy(dx: 12, dy: 0)
    }

    override func placeholderRect(forBounds bounds: CGRect) -> CGRect {
        textRect(forBounds: bounds)
    }
}
