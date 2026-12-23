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
    private var source: [String: String]?
    private var load: (@MainActor () async throws -> UIImage?)?
    private var loading: Task<Void, Never>?

    func bind(_ source: [String: String]?, load: (@MainActor () async throws -> UIImage?)? = nil) {
        let previous = self.source
        self.source = source
        self.load = load
        image.contentMode = source?["fit"] == "contain" ? .scaleAspectFit : .scaleAspectFill
        if window != nil, let displayed = image.image, canKeepDisplayedPhoto(previous, source) {
            report(displayed)
            return
        }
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

    private func report(_ bitmap: UIImage?) {
        onPhotoLoad([
            "width": bitmap?.size.width ?? 0, "height": bitmap?.size.height ?? 0,
            "requestId": source?["requestId"] ?? "",
        ])
    }

    private func refresh() {
        loading?.cancel()
        image.image = nil
        guard window != nil, let load else { return }
        loading = Task { [weak self] in
            let bitmap = try? await load()
            guard let self, !Task.isCancelled else { return }
            image.image = bitmap
            report(bitmap)
        }
    }
}
