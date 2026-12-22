// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import UniformTypeIdentifiers

/// The photo picker and share sheet both lend files through NSItemProvider.
/// A provider's temporary URL expires when its completion handler returns.
@MainActor
enum ItemImport {
    static func collect(_ providers: [NSItemProvider], in directory: URL, photosOnly: Bool) async throws
        -> ShareContents {
        guard !providers.isEmpty, providers.count <= ImportedFile.maximumCount else {
            throw ImportFailure.tooLarge
        }
        var messages: [String] = []
        var files: [ImportedFile] = []
        var remaining = ImportedFile.maximumBytes
        for source in providers {
            try Task.checkCancellation()
            let types = source.registeredTypeIdentifiers.compactMap(UTType.init)
            let url = types.contains { $0.conforms(to: .url) && !$0.conforms(to: .fileURL) }
            let file = types.contains { $0.conforms(to: .fileURL) }
            // A file URL is a file, never text for a remote recipient.
            if !photosOnly && url && !file {
                let link = try await webpage(source)
                messages.append(link)
            } else if !photosOnly && !file && types.contains(where: { $0.conforms(to: .plainText) }) {
                messages.append(try await text(source))
            } else {
                guard let type = types.first(where: {
                    $0.conforms(to: .data) && !$0.conforms(to: .url) &&
                    (!photosOnly || $0.conforms(to: .image) || $0.conforms(to: .movie))
                }) else { throw ImportFailure.invalid }
                let item = try await copy(source, type: type, in: directory, limit: remaining)
                files.append(item)
                remaining -= item.bytes
            }
        }
        let contents = ShareContents(text: messages.joined(separator: "\n"), files: files, created: Date())
        try contents.validate(in: directory, now: Date())
        return contents
    }

    private static func webpage(_ provider: NSItemProvider) async throws -> String {
        try await withCheckedThrowingContinuation { result in
            provider.loadObject(ofClass: NSURL.self) { object, _ in
                guard let url = object as? URL, let scheme = url.scheme?.lowercased(),
                      ["https", "http"].contains(scheme), url.host != nil, url.user == nil, url.password == nil else {
                    result.resume(throwing: ImportFailure.invalid)
                    return
                }
                result.resume(returning: url.absoluteString)
            }
        }
    }

    private static func text(_ provider: NSItemProvider) async throws -> String {
        try await withCheckedThrowingContinuation { result in
            provider.loadObject(ofClass: NSString.self) { object, _ in
                guard let string = object as? String, string.utf16.count <= 60_000 else {
                    result.resume(throwing: ImportFailure.invalid)
                    return
                }
                result.resume(returning: string)
            }
        }
    }

    private static func copy(_ source: NSItemProvider, type: UTType,
                             in directory: URL, limit: Int) async throws -> ImportedFile {
        let label = source.suggestedName
        return try await withCheckedThrowingContinuation { result in
            source.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, _ in
                do {
                    guard let url else { throw ImportFailure.invalid }
                    result.resume(returning: try ImportedFile.copy(url, to: directory, name: label, type: type,
                        photo: type.conforms(to: .image), remaining: limit))
                } catch { result.resume(throwing: error) }
            }
        }
    }
}
