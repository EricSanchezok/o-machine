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

    init(staged: URL, label: String, export: FileExport, release: @escaping @Sendable () -> Void) async throws {
        let suffix: String
        switch export {
        case .inspectImage:
            let type: UTType
            if let native = try? PhotoDecoder.inspect(staged) {
                type = native
                compatibilityPreview = nil
            } else {
                let checked = try await PhotoDecoder.compatibleOriginal(staged)
                type = checked.type
                compatibilityPreview = checked.preview
            }
            guard let ext = type.preferredFilenameExtension, !ext.isEmpty, ext.count <= 10,
                  ext.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else {
                throw HostFailure.invalidAttachment
            }
            imageType = type
            suffix = ext
        case let .useType(_, ext):
            imageType = nil
            compatibilityPreview = nil
            suffix = ext
        }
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
