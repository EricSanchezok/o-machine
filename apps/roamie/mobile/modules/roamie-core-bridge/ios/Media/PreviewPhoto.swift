// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Only used after the provisional writer has verified the entire file.
/// Decode the first frame off the main actor and respect camera orientation.
struct PreviewPhoto: Sendable {
    let file: URL
    let type: UTType

    init(file: URL) throws {
        guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
              let identifier = CGImageSourceGetType(source) as String?,
              let type = UTType(identifier), type.conforms(to: .image),
              let info = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = info[kCGImagePropertyPixelWidth] as? Int,
              let height = info[kCGImagePropertyPixelHeight] as? Int,
              (1...65_536).contains(width), (1...65_536).contains(height),
              width * height <= 160_000_000 else { throw HostFailure.invalidAttachment }
        self.file = file
        self.type = type
    }

    nonisolated func decode() async throws -> CGImage {
        try Task.checkCancellation()
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 2048,
            kCGImageSourceShouldCacheImmediately: true
        ]
        guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        else { throw HostFailure.invalidAttachment }
        return image
    }

    nonisolated func copyData() async throws -> Data {
        try Task.checkCancellation()
        return try Data(contentsOf: file)
    }
}
