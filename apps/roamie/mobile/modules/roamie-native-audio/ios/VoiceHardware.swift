// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

public typealias InputHandler = @Sendable (_ pcm: Data, _ echoControlled: Bool) throws -> Bool

public struct AudioRoute: Equatable {
    public let id: String
    public let name: String
}

public enum AudioRouteMode: Sendable {
    case call
    case holdCapture
    case mediaPlayback

    public var recordsInput: Bool { self != .mediaPlayback }
    public var isCall: Bool { self == .call }
}

public enum AudioInterruption: Sendable {
    case system
    case outputLost
}

/// The coordinator owns the turn. The device owns its audio graph and active ports.
@MainActor
public protocol VoiceHardware: AnyObject {
    var availableRoutes: [AudioRoute] { get }
    var currentRoute: String { get }
    var outputName: String? { get }
    var onChange: (() -> Void)? { get set }
    var onInterruption: ((AudioInterruption) -> Void)? { get set }
    func select(_ id: String) throws
    func start(playing: Bool, mode: AudioRouteMode, onFrame: InputHandler?, onFailure: @escaping @Sendable () -> Void) throws
    func play(_ wave: Data, meter: @escaping @MainActor (Double) -> Void) async throws
    func setPlaybackPaused(_ paused: Bool)
    func stopCapture()
    func stopPlayback()
    func stop(resetRoute: Bool)
}
