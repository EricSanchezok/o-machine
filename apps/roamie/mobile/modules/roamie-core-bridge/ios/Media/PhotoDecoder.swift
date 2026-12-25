// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.


import Foundation
import ImageIO
import UniformTypeIdentifiers
import o_machine_roamie_ffi

/// Image I/O identifies original bytes independently of both the MIME hint and the label.
/// Always materialize pixels off the UI thread, including the first frame of a derivative.
enum PhotoDecoder {
    static let maxLocalPhotoBytes = 20 * 1024 * 1024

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

    // Only a verified image gets an image extension. A missing codec or
    // an over-budget preview still allows the exact original as a data file.
    static func identify(_ file: URL) async throws -> (type: UTType, preview: Data?)? {
        if let native = try? inspect(file) { return (native, nil) }
        do {
            let checked = try await compatibleOriginal(file)
            return (checked.type, checked.preview)
        } catch HostFailure.invalidAttachment {
            return nil
        } catch ImportFailure.tooLarge {
            return nil
        }
    }

    static func compatibleOriginal(_ file: URL) async throws -> (type: UTType, preview: Data) {
        let input = try ImportedFile.openRegular(file, limit: maxLocalPhotoBytes)
        defer { try? input.close() }
        guard let prefix = try input.read(upToCount: 32),
              let hint = detectImageType(prefix: prefix),
              let type = UTType(mimeType: hint.mime), type.conforms(to: .image) else {
            throw HostFailure.invalidAttachment
        }
        try input.seek(toOffset: 0)
        guard let bytes = try input.readToEnd(),
              let preview = try await previewOriginalPhoto(bytes: bytes) else {
            throw HostFailure.invalidAttachment
        }
        try Task.checkCancellation()
        return (type, preview)
    }

    static func original(_ item: OriginalFile) async throws -> CGImage {
        try Task.checkCancellation()
        if let data = item.compatibilityPreview { return try await preview(data) }
        guard item.imageType != nil, let source = CGImageSourceCreateWithURL(item.file as CFURL, nil) else {
            throw HostFailure.invalidAttachment
        }
        defer { withExtendedLifetime(item) {} }
        do {
            return try decode(source, edge: 2048)
        } catch HostFailure.invalidAttachment {
            let checked = try await compatibleOriginal(item.file)
            return try await preview(checked.preview)
        }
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
