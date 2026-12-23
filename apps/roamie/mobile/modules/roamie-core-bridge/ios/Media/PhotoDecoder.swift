// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.


import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Image I/O identifies original bytes independently of both the MIME hint and the label.
/// Always materialize pixels off the UI thread, including the first frame of a derivative.
enum PhotoDecoder {
    static func inspect(_ file: URL) throws -> UTType {
        guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
              let identifier = CGImageSourceGetType(source) as String?,
              let type = UTType(identifier), type.conforms(to: .image), type != .svg,
              let info = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = info[kCGImagePropertyPixelWidth] as? Int,
              let height = info[kCGImagePropertyPixelHeight] as? Int,
              (1...65_536).contains(width), (1...65_536).contains(height),
              width * height <= 160_000_000 else { throw HostFailure.invalidAttachment }
        return type
    }

    static func original(_ item: OriginalFile) async throws -> CGImage {
        try Task.checkCancellation()
        guard item.imageType != nil, let source = CGImageSourceCreateWithURL(item.file as CFURL, nil) else {
            throw HostFailure.invalidAttachment
        }
        defer { withExtendedLifetime(item) {} }
        return try decode(source, edge: 2048)
    }

    static func preview(_ data: Data) async throws -> CGImage {
        try Task.checkCancellation()
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else {
            throw HostFailure.invalidAttachment
        }
        return try decode(source, edge: 1280)
    }

    private static func decode(_ source: CGImageSource, edge: Int) throws -> CGImage {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: edge,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        else { throw HostFailure.invalidAttachment }
        return image
    }
}
