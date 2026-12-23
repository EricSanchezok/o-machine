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
        let purpose = source?["purpose"]
        image.contentMode = purpose == "viewer" || purpose == "original" || purpose == "gallery" || purpose == "selected" ? .scaleAspectFit : .scaleAspectFill
        // A permission change only replaces the loader for future attachments.
        // Never carry a displayed image across a change of session or photo.
        if let displayed = image.image, let source, let previous,
           source["requestId"] != nil, previous["requestId"] != nil,
           source["generation"] == previous["generation"], source["kind"] == previous["kind"],
           source["id"] == previous["id"] {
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

    private func report(_ thumbnail: UIImage?) {
        onPhotoLoad([
            "width": thumbnail?.size.width ?? 0, "height": thumbnail?.size.height ?? 0,
            "requestId": source?["requestId"] ?? "",
        ])
    }

    private func refresh() {
        loading?.cancel()
        image.image = nil
        guard window != nil, let load else { return }
        loading = Task { [weak self] in
            let thumbnail = try? await load()
            guard let self, !Task.isCancelled else { return }
            image.image = thumbnail
            report(thumbnail)
        }
    }
}
