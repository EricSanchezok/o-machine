// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.


import Foundation
import UniformTypeIdentifiers
import o_machine_roamie_ffi

/// Quick Look, the share controller and the file picker hold this file only while in use.
/// Releasing the last owner schedules removal on the media actor, even after a cancelled sheet.
final class OriginalFile: Sendable {
    let file: URL
    let imageType: UTType?
    let compatibilityPreview: Data?
    private let release: @Sendable () -> Void

    init(staged: URL, label: String, export: FileExport, requireImage: Bool,
         release: @escaping @Sendable () -> Void) async throws {
        let suffix: String
        switch export {
        case .inspectImage:
            if let verified = try await PhotoDecoder.identify(staged),
               let ext = verified.type.preferredFilenameExtension, !ext.isEmpty, ext.count <= 10,
               ext.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) {
                imageType = verified.type
                compatibilityPreview = requireImage ? verified.preview : nil
                suffix = ext
            } else {
                guard !requireImage else { throw HostFailure.invalidAttachment }
                imageType = nil
                compatibilityPreview = nil
                suffix = "bin"
            }
        case let .useType(_, ext):
            imageType = nil
            compatibilityPreview = nil
            suffix = ext
        }
        try Task.checkCancellation()
        var stem = (ImportedFile.label(label) as NSString).deletingPathExtension
        while stem.utf8.count > 200 { stem.removeLast() }
        if stem.isEmpty || stem.hasPrefix(".") { stem = "Roamie" }
        let directory = staged.deletingLastPathComponent()
        file = directory.appendingPathComponent(stem).appendingPathExtension(suffix)
        guard file.deletingLastPathComponent().standardizedFileURL == directory.standardizedFileURL else {
            throw HostFailure.invalidAttachment
        }
        try FileManager.default.moveItem(at: staged, to: file)
        self.release = release
    }

    deinit { release() }

    func copyData() async throws -> Data {
        try Task.checkCancellation()
        return try Data(contentsOf: file)
    }
}
