// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFoundation
import UIKit

/// Session setup, capture and teardown stay off the main thread. Only the first
/// matching code can complete a scan, and its value stays in the native host.
private final class CodeReader: NSObject, AVCaptureMetadataOutputObjectsDelegate, @unchecked Sendable {
    typealias Completion = @MainActor @Sendable (Result<String, HostFailure>) -> Void
    let session = AVCaptureSession()
    private let queue = DispatchQueue(label: "dev.omachine.roamie.pairing")
    private var result: Completion?

    func start(_ completion: @escaping Completion) {
        queue.async { [self] in
            result = completion
            guard let device = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: device),
                  session.canAddInput(input) else { return finish(.failure(.unavailable)) }
            session.addInput(input)
            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { return finish(.failure(.unavailable)) }
            session.addOutput(output)
            guard output.availableMetadataObjectTypes.contains(.qr) else { return finish(.failure(.unavailable)) }
            output.setMetadataObjectsDelegate(self, queue: queue)
            output.metadataObjectTypes = [.qr]
            session.startRunning()
            if !session.isRunning { finish(.failure(.unavailable)) }
        }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject],
                        from connection: AVCaptureConnection) {
        for case let code as AVMetadataMachineReadableCodeObject in objects {
            if let value = code.stringValue, value.hasPrefix("om://p/"), value.utf8.count <= 16_384 {
                finish(.success(value))
                return
            }
        }
    }

    private func finish(_ outcome: Result<String, HostFailure>) {
        guard let completion = result else { return }
        result = nil
        if session.isRunning { session.stopRunning() }
        Task { @MainActor in completion(outcome) }
    }

    func stop() {
        queue.async { [self] in
            result = nil
            if session.isRunning { session.stopRunning() }
        }
    }
}

@MainActor
final class PairingScanner: UIViewController {
    private let reader = CodeReader()
    private lazy var preview = AVCaptureVideoPreviewLayer(session: reader.session)
    private var response: CheckedContinuation<String?, Error>?

    static func scan(from presenter: UIViewController) async throws -> String? {
        try await requireCameraAccess()
        guard presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil else {
            throw HostFailure.unavailable
        }
        return try await withCheckedThrowingContinuation { result in
            let scanner = PairingScanner()
            scanner.response = result
            scanner.modalPresentationStyle = .fullScreen
            presenter.present(scanner, animated: true)
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        preview.videoGravity = .resizeAspectFill
        view.layer.addSublayer(preview)
        let hint = UILabel()
        hint.text = SystemText.scanHint
        hint.font = .preferredFont(forTextStyle: .headline)
        hint.adjustsFontForContentSizeCategory = true
        hint.numberOfLines = 0
        hint.textColor = .white
        hint.textAlignment = .center

        var config = UIButton.Configuration.filled()
        config.title = SystemText.cancel
        config.baseForegroundColor = .black
        config.baseBackgroundColor = .white
        config.cornerStyle = .capsule
        let cancelButton = UIButton(configuration: config, primaryAction: UIAction { [weak self] _ in self?.cancel() })
        let controls = UIStackView(arrangedSubviews: [hint, cancelButton])
        controls.axis = .vertical
        controls.spacing = 16
        controls.backgroundColor = UIColor.black.withAlphaComponent(0.7)
        controls.layer.cornerRadius = 24
        controls.isLayoutMarginsRelativeArrangement = true
        controls.directionalLayoutMargins = .init(top: 20, leading: 16, bottom: 16, trailing: 16)
        controls.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(controls)
        let safe = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            cancelButton.heightAnchor.constraint(greaterThanOrEqualToConstant: 52),
            controls.bottomAnchor.constraint(equalTo: safe.bottomAnchor, constant: -16),
            controls.centerXAnchor.constraint(equalTo: safe.centerXAnchor),
            controls.widthAnchor.constraint(lessThanOrEqualToConstant: 480),
            controls.widthAnchor.constraint(lessThanOrEqualTo: safe.widthAnchor, constant: -32),
            controls.widthAnchor.constraint(greaterThanOrEqualToConstant: 220)
        ])
        NotificationCenter.default.addObserver(self, selector: #selector(enteredBackground(_:)),
            name: UIApplication.didEnterBackgroundNotification, object: nil)
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview.frame = view.bounds
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard response != nil else { return }
        reader.start { [weak self] outcome in self?.finish(outcome.map(Optional.some)) }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        reader.stop()
        response?.resume(returning: nil)
        response = nil
    }

    @objc private func enteredBackground(_ notification: Notification) { cancel() }

    private func cancel() { finish(.success(nil)) }

    private func finish(_ result: Result<String?, HostFailure>) {
        guard let response else { return }
        self.response = nil
        reader.stop()
        dismiss(animated: true) { response.resume(with: result.mapError { $0 as Error }) }
    }
}
