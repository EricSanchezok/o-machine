// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ExpoModulesCore
import UIKit

/// Never export the file, image data or a bearer URL to the screen.
@MainActor
class PhotoThumbnailView: ExpoView {
    let onThumbnail = EventDispatcher()
    private let image = UIImageView()
    private var load: (@MainActor () async throws -> Data?)?
    private var loading: Task<Void, Never>?

    func bind(_ load: (@MainActor () async throws -> Data?)?) {
        self.load = load
        refresh()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if image.superview == nil {
            image.contentMode = .scaleAspectFill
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
            let data = try? await load()
            guard let self, !Task.isCancelled else { return }
            let thumbnail = data.flatMap { UIImage(data: $0) }
            image.image = thumbnail
            onThumbnail(["width": thumbnail?.size.width ?? 0, "height": thumbnail?.size.height ?? 0])
        }
    }
}
