// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFoundation
import Network
import UIKit
import o_machine_roamie_ffi

/// Window state, permissions and connectivity are facts. Rust owns when to
/// suspend the transports and when to reconnect. Stop capture synchronously.
@MainActor
final class DeviceLifecycle: NSObject {
    private let host: RuntimeHost
    private let voice: VoiceCoordinator
    private let notifications: NotificationCoordinator
    private let media: PrivateMedia
    private let path = NWPathMonitor()
    private var running = false
    private var snapshotCovers: [UIView] = []
    private var backgroundCount = 0
    private var microphonePromptOpen = false
    private var locationPromptOpen = false
    private var transition = 0
    private var permissionResume: CheckedContinuation<Void, Never>?

    init(host: RuntimeHost, voice: VoiceCoordinator, notifications: NotificationCoordinator, media: PrivateMedia) {
        self.host = host
        self.voice = voice
        self.notifications = notifications
        self.media = media
    }

    static var application: ApplicationState {
        switch UIApplication.shared.applicationState {
        case .active: return .foreground
        case .inactive: return .inactive
        default: return .background
        }
    }

    static var microphonePermitted: Bool { AVCaptureDevice.authorizationStatus(for: .audio) == .authorized }

    static var initial: HostState {
        let voice = VoiceCapabilities(microphonePermitted: microphonePermitted, allowBackgroundPlayback: false,
                                      recognition: .unavailable, playback: .unavailable)
        return HostState(application: application, network: .unknown,
                         device: DeviceCapabilities(voice: voice, notificationsPermitted: false))
    }

    func start() {
        guard !running else { return }
        running = true
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(trimHistory(_:)),
                           name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        for name in [UIApplication.didBecomeActiveNotification, UIApplication.willResignActiveNotification,
                     UIApplication.didEnterBackgroundNotification, UIApplication.willEnterForegroundNotification,
                     UIApplication.protectedDataWillBecomeUnavailableNotification] {
            center.addObserver(self, selector: #selector(change(_:)), name: name, object: nil)
        }
        path.pathUpdateHandler = { [weak self] current in
            let network: NetworkState
            switch current.status {
            case .satisfied: network = .online
            case .unsatisfied: network = .offline
            default: network = .unknown
            }
            Task { @MainActor in await self?.updatePath(network) }
        }
        path.start(queue: DispatchQueue(label: "dev.omachine.roamie.connectivity"))
    }

    @objc private func trimHistory(_: Notification) {
        Task { @MainActor [weak self] in
            guard let self, running else { return }
            _ = try? await host.current().onMemoryWarning(retainLatest: 24)
        }
    }

    private func updatePath(_ network: NetworkState) async {
        guard running else { return }
        if network == .online, host.state.network == .online {
            try? await host.current().onNetworkPathChanged()
        } else {
            try? await host.update { $0.network = network }
        }
    }

    private static let coverMarkSize: CGFloat = 120

    /// Cover before the switcher becomes visible. Reconcile new scene or modal
    /// windows during backgrounding without installing duplicate covers.
    private func coverTaskPreview() {
        let app = UIApplication.shared
        var windows = app.connectedScenes.compactMap { $0 as? UIWindowScene }.flatMap(\.windows)
        if let main = app.delegate?.window ?? nil, !windows.contains(main) { windows.append(main) }
        for window in windows where !window.isHidden && window.windowLevel == .normal {
            if let cover = snapshotCovers.first(where: { $0.superview === window }) {
                window.bringSubviewToFront(cover)
                continue
            }
            let cover = UIView(frame: window.bounds)
            cover.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            switch UserDefaults.standard.string(forKey: "appearance") {
            case "light": cover.overrideUserInterfaceStyle = .light
            case "dark": cover.overrideUserInterfaceStyle = .dark
            default: break
            }
            cover.backgroundColor = UIColor(named: "SplashScreenBackground") ?? .systemBackground
            cover.isUserInteractionEnabled = false
            let mark = UIImageView(image: UIImage(named: "SplashScreenLogo"))
            mark.contentMode = .scaleAspectFit
            mark.translatesAutoresizingMaskIntoConstraints = false
            cover.addSubview(mark)
            NSLayoutConstraint.activate([
                mark.centerXAnchor.constraint(equalTo: cover.centerXAnchor),
                mark.centerYAnchor.constraint(equalTo: cover.centerYAnchor),
                mark.widthAnchor.constraint(equalToConstant: Self.coverMarkSize),
                mark.heightAnchor.constraint(equalToConstant: Self.coverMarkSize),
            ])
            window.addSubview(cover)
            snapshotCovers.append(cover)
        }
    }

    private func uncoverTaskPreview() {
        snapshotCovers.forEach { $0.removeFromSuperview() }
        snapshotCovers.removeAll()
    }

    func setLocationPromptOpen(_ open: Bool) {
        guard locationPromptOpen != open else { return }
        locationPromptOpen = open
        guard !open, running else { return }
        // If the scene remained inactive or moved to background when the location
        // permission sheet closed or timed out, reconcile audio and host state now.
        let current = Self.application
        if current != .foreground {
            reconcileState(current)
        }
    }

    @objc private func change(_ notice: Notification) {
        let application: ApplicationState
        switch notice.name {
        case UIApplication.didBecomeActiveNotification:
            uncoverTaskPreview()
            Task { [media] in await media.sweepTemporary() }
            application = .foreground
        case UIApplication.willResignActiveNotification:
            if locationPromptOpen {
                // Keep active voice/hands-free audio alive during the transient
                // system location permission alert; backgrounding or locking still
                // triggers didEnterBackground / protectedDataWillBecomeUnavailable.
                return
            }
            coverTaskPreview()
            application = .inactive
        case UIApplication.didEnterBackgroundNotification:
            coverTaskPreview()
            backgroundCount += 1
            application = .background
        case UIApplication.protectedDataWillBecomeUnavailableNotification:
            coverTaskPreview()
            voice.suspendAudio()
            return
        default: application = .inactive
        }
        reconcileState(application)
    }

    private func reconcileState(_ application: ApplicationState) {
        if application != .inactive { finishPermissionTransition() }
        transition += 1
        let version = transition
        if application != .foreground {
            if application == .inactive { coverTaskPreview() }
            voice.suspendAudio(preservePermissionRequest: application == .inactive && microphonePromptOpen)
        }
        Task {
            guard running, transition == version else { return }
            try? await host.update {
                $0.application = application
                $0.device.voice.microphonePermitted = Self.microphonePermitted
            }
            guard running, transition == version, application == .foreground else { return }
            AppEntries.shared.foreground()
            await updatePermission()
            await notifications.refresh()
        }
    }

    func updatePermission() async {
        let allowed = await notifications.permitted()
        guard running else { return }
        try? await host.update { $0.device.notificationsPermitted = allowed }
    }

    /// A permission alert temporarily resigns active. A trip to another app
    /// invalidates the gesture even if the user subsequently grants access.
    func requireMicrophone() async throws {
        let before = backgroundCount
        if AVCaptureDevice.authorizationStatus(for: .audio) == .notDetermined {
            guard !microphonePromptOpen else { throw HostFailure.staleOperation }
            microphonePromptOpen = true
            defer { microphonePromptOpen = false }
            _ = await AVCaptureDevice.requestAccess(for: .audio)
            if running, Self.application == .inactive, Self.microphonePermitted, before == backgroundCount {
                guard permissionResume == nil else { throw HostFailure.staleOperation }
                await withCheckedContinuation { permissionResume = $0 }
            }
        }
        guard Self.microphonePermitted else { throw HostFailure.permissionRequired }
        guard running, Self.application == .foreground, before == backgroundCount else { throw HostFailure.cancelled }
        try await host.update {
            $0.application = .foreground
            $0.device.voice.microphonePermitted = true
        }
        guard running, Self.application == .foreground, before == backgroundCount else { throw HostFailure.cancelled }
    }

    private func finishPermissionTransition() {
        permissionResume?.resume()
        permissionResume = nil
    }

    func stop() {
        finishPermissionTransition()
        running = false
        uncoverTaskPreview()
        transition += 1
        NotificationCenter.default.removeObserver(self)
        path.cancel()
    }
}
