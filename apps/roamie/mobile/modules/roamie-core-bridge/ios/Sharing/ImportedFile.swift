// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Darwin
import Foundation
import UniformTypeIdentifiers

enum ImportFailure: Error {
    case invalid, tooLarge, unavailable, expired
}

/// A file's source name is a display label. Only locally generated UUIDs form paths.
struct ImportedFile: Codable, Equatable, Sendable {
    static let maximumCount = 8
    static let maximumBytes = 50 * 1024 * 1024
    let key: UUID
    let name: String
    let mime: String
    let bytes: Int
    let photo: Bool
    // The share extension cannot inspect encoded pixels. Older manifests
    // carry only the original, MIME-filtered photo flag.
    var requestedPhotoOptimization: Bool?

    func location(in directory: URL) -> URL { directory.appendingPathComponent(key.uuidString) }

    static func label(_ value: String) -> String {
        let trimmed = value.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last ?? ""
        let filtered = trimmed.unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0) &&
            !(0x202A...0x202E).contains($0.value) && !(0x2066...0x2069).contains($0.value)
        }
        let result = String(String.UnicodeScalarView(filtered).prefix(180))
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return result.isEmpty || result == "." || result == ".." ? "file" : result
    }

    /// Copy within the provider's callback. Open once to keep validation and
    /// reads on the same regular file, with no symlink or FIFO traversal.
    static func copy(_ source: URL, to directory: URL, name hint: String? = nil,
                     type: UTType? = nil, photo: Bool, remaining: Int) throws -> ImportedFile {
        guard source.isFileURL else { throw ImportFailure.invalid }
        let input = try openRegular(source, limit: remaining)
        defer { try? input.close() }
        let key = UUID()
        let destination = directory.appendingPathComponent(key.uuidString)
        let fd = open(destination.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw ImportFailure.unavailable }
        let output = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        do {
            var count = 0
            while let data = try input.read(upToCount: 64 * 1024), !data.isEmpty {
                guard count <= remaining - data.count else { throw ImportFailure.tooLarge }
                try output.write(contentsOf: data)
                count += data.count
            }
            try output.close()
            guard count > 0 else { throw ImportFailure.invalid }
            let name = label(hint ?? source.lastPathComponent)
            let detected = UTType(filenameExtension: source.pathExtension)
            let mime = type?.preferredMIMEType ?? detected?.preferredMIMEType ?? "application/octet-stream"
            return ImportedFile(key: key, name: name, mime: mime, bytes: count,
                photo: photo && mime.lowercased().hasPrefix("image/"), requestedPhotoOptimization: photo)
        } catch {
            try? output.close()
            try? FileManager.default.removeItem(at: destination)
            throw error
        }
    }

    static func openRegular(_ url: URL, limit: Int) throws -> FileHandle {
        let fd = open(url.path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw ImportFailure.unavailable }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size > 0 else {
            try file.close()
            throw ImportFailure.invalid
        }
        guard info.st_size <= limit else {
            try file.close()
            throw ImportFailure.tooLarge
        }
        return file
    }

    func validate(in directory: URL) throws {
        guard name == Self.label(name), mime.utf8.count <= 128,
              mime.range(of: #"^[a-zA-Z0-9.+_-]+/[a-zA-Z0-9.+_-]+$"#, options: .regularExpression) != nil,
              !photo || mime.lowercased().hasPrefix("image/") else { throw ImportFailure.invalid }
        let file = try Self.openRegular(location(in: directory), limit: Self.maximumBytes)
        defer { try? file.close() }
        guard try file.seekToEnd() == bytes else { throw ImportFailure.invalid }
    }
}
