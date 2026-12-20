// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFoundation

@MainActor
func requireCameraAccess() async throws {
    switch AVCaptureDevice.authorizationStatus(for: .video) {
    case .authorized: return
    case .notDetermined:
        if await AVCaptureDevice.requestAccess(for: .video) { return }
    default: break
    }
    throw HostFailure.permissionRequired
}
