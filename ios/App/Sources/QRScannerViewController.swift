import AVFoundation
import UIKit

/// Starting and stopping the camera blocks, so both run on a queue of their own.
/// Only that queue touches the session once the scanner is set up.
private final class Camera: @unchecked Sendable {
    let session = AVCaptureSession()
    private let queue = DispatchQueue(label: "qr-scanner")

    func start() {
        queue.async { self.session.startRunning() }
    }

    func stop() {
        queue.async { self.session.stopRunning() }
    }
}

/// Reads one QR and hands its text over.
final class QRScannerViewController: UIViewController {
    private let camera: Camera
    private let preview: AVCaptureVideoPreviewLayer
    private var found: ((String) -> Void)?

    /// Nil when the phone has no camera to give.
    init?(found: @escaping (String) -> Void) {
        let camera = Camera()
        let output = AVCaptureMetadataOutput()
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              camera.session.canAddInput(input), camera.session.canAddOutput(output)
        else { return nil }
        camera.session.addInput(input)
        camera.session.addOutput(output)
        // The types are known only once the output has a camera.
        guard output.availableMetadataObjectTypes.contains(.qr) else { return nil }
        output.metadataObjectTypes = [.qr]
        self.camera = camera
        preview = AVCaptureVideoPreviewLayer(session: camera.session)
        self.found = found
        super.init(nibName: nil, bundle: nil)
        output.setMetadataObjectsDelegate(self, queue: .main)
        modalPresentationStyle = .fullScreen
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("no storyboard") }

    /// The preview does not turn with the phone.
    override var supportedInterfaceOrientations: UIInterfaceOrientationMask { .portrait }
    override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        preview.videoGravity = .resizeAspectFill
        view.layer.addSublayer(preview)

        let hint = Style.label("Point the camera at the QR", size: 14, weight: .semibold, color: .white)
        hint.textAlignment = .center
        let cancel = Style.button("Cancel", .secondary) { [weak self] in self?.dismiss(animated: true) }
        let column = UIStackView(arrangedSubviews: [hint, cancel])
        column.axis = .vertical
        column.spacing = 18
        column.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(column)
        NSLayoutConstraint.activate([
            column.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 24),
            column.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -24),
            column.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -24),
        ])
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview.frame = view.bounds
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        camera.start()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        camera.stop()
    }

    private func read(_ text: String) {
        guard let found else { return }
        self.found = nil
        dismiss(animated: true) { found(text) }
    }
}

extension QRScannerViewController: AVCaptureMetadataOutputObjectsDelegate {
    /// AVFoundation does not mark this as main-thread work, but it arrives on
    /// the main queue the scanner asked for.
    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        let texts = metadataObjects.compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }
        guard let text = texts.first else { return }
        MainActor.assumeIsolated { read(text) }
    }
}
