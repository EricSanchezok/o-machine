// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ExpoModulesCore
import UIKit

/// Never export the file, image data or a bearer URL to the screen.
@MainActor
class NativePhotoView: ExpoView {
    let onPhotoLoad = EventDispatcher()
    private let image = UIImageView()
    private var load: (@MainActor () async throws -> UIImage?)?
    private var loading: Task<Void, Never>?

    func bind(fit: Bool = false, _ load: (@MainActor () async throws -> UIImage?)?) {
        image.contentMode = fit ? .scaleAspectFit : .scaleAspectFill
        self.load = load
        refresh()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if image.superview == nil {
            image.clipsToBounds = true
            image.isAccessibilityElement = false
            addSubview(image)
        }
        refresh()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        image.frame = bounds
    }

    private func refresh() {
        loading?.cancel()
        image.image = nil
        guard window != nil, let load else { return }
        loading = Task { [weak self] in
            let thumbnail = try? await load()
            guard let self, !Task.isCancelled else { return }
            image.image = thumbnail
            onPhotoLoad(["width": thumbnail?.size.width ?? 0, "height": thumbnail?.size.height ?? 0])
        }
    }
}
