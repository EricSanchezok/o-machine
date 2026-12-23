// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Rust can request partial reads. The callback never hands out the source path.
final class UploadReader: MediaReader, @unchecked Sendable {
    private let lock = NSLock()
    private let data: Data
    private var cursor = 0

    init(_ data: Data) { self.data = data }

    func read(maxBytes: UInt32) throws -> Data {
        lock.withLock {
            let start = cursor
            cursor = min(data.count, start + Int(maxBytes))
            return data.subdata(in: start..<cursor)
        }
    }
}

/// A late or out-of-order callback cannot append to a verified original.
final class OriginalWriter: MediaWriter, @unchecked Sendable {
    private let lock = NSLock()
    private var file: FileHandle?
    private var total: UInt64?
    private var written: UInt64 = 0

    init(destination: URL) throws {
        let fd = open(destination.path, O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw HostFailure.storage }
        file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    }

    func write(offset: UInt64, totalBytes: UInt64, bytes: Data) throws {
        try lock.withLock {
            guard let file, !bytes.isEmpty, written == offset, totalBytes <= ImportedFile.maximumBytes,
                  offset <= totalBytes, bytes.count <= totalBytes - offset, total == nil || total == totalBytes else {
                throw MediaIoFailure.Unavailable
            }
            do { try file.write(contentsOf: bytes) }
            catch { throw MediaIoFailure.Unavailable }
            total = totalBytes
            written += UInt64(bytes.count)
        }
    }

    func finish() throws {
        try lock.withLock {
            guard let handle = file else { throw HostFailure.invalidAttachment }
            file = nil
            try handle.close()
            guard total == written, written > 0 else { throw HostFailure.invalidAttachment }
        }
    }

    func discard() {
        lock.withLock {
            try? file?.close()
            file = nil
        }
    }
}
