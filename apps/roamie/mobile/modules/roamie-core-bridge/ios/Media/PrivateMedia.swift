// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import UniformTypeIdentifiers
import o_machine_roamie_ffi

struct LocalFile: Sendable {
    let id: String
    let file: ImportedFile

    var display: [String: Any] {
        ["id": id, "name": file.name, "mime": file.mime, "bytes": file.bytes, "photo": file.photo]
    }
}

struct PendingShare: Sendable {
    let id: String
    let created: Date
    let text: String
    let files: [LocalFile]

    var display: [String: Any] {
        ["kind": "share", "id": id, "text": text, "files": files.map(\.display)]
    }
}

actor PrivateMedia {
    private let imports: URL
    private let previews: URL
    private var files: [String: ImportedFile] = [:]

    init(caches: URL) throws {
        let directory = try StorageLocation.privateRoot(caches, name: "RoamieAttachments")
        let root = URL(fileURLWithPath: directory, isDirectory: true)
        imports = root.appendingPathComponent("files", isDirectory: true)
        previews = root.appendingPathComponent("previews", isDirectory: true)
        let manager = FileManager.default
        let cutoff = Date(timeIntervalSinceNow: -24 * 3600)
        for folder in [imports, previews] {
            try manager.createDirectory(at: folder, withIntermediateDirectories: true,
                                        attributes: [.posixPermissions: 0o700])
            for item in try manager.contentsOfDirectory(at: folder,
                                                       includingPropertiesForKeys: [.contentModificationDateKey]) {
                let date = try? item.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
                if let date, date < cutoff { try? manager.removeItem(at: item) }
            }
        }
    }

    /// The picker and the share extension hand over a complete set. An error
    /// during any transfer must not silently deliver a partial selection.
    func accept(_ batch: ImportBatch) throws -> [LocalFile] {
        defer { batch.discard() }
        try batch.contents.validate(in: batch.directory, now: Date())
        var received: [LocalFile] = []
        do {
            for file in batch.contents.files {
                try FileManager.default.moveItem(at: file.location(in: batch.directory), to: file.location(in: imports))
                let id = localIdentifier()
                files[id] = file
                received.append(LocalFile(id: id, file: file))
            }
            return received
        } catch {
            received.forEach { release($0.id) }
            throw error
        }
    }

    func claimShare() throws -> PendingShare? {
        guard let batch = try ShareInbox.applicationGroup().claim() else { return nil }
        let content = batch.contents
        return try PendingShare(id: localIdentifier(), created: content.created, text: content.text, files: accept(batch))
    }

    func release(_ id: String) {
        if let file = files.removeValue(forKey: id) {
            try? FileManager.default.removeItem(at: file.location(in: imports))
        }
    }

    private func read(_ file: ImportedFile) throws -> Data {
        let input = try ImportedFile.openRegular(file.location(in: imports), limit: file.bytes)
        defer { try? input.close() }
        guard let data = try input.read(upToCount: file.bytes), data.count == file.bytes else {
            throw HostFailure.invalidAttachment
        }
        return data
    }

    func thumbnail(session: SessionHandle, kind: String, id: String, purpose: String?) async throws -> Data? {
        switch kind {
        case "local":
            guard let file = files[id], file.bytes <= 8 * 1024 * 1024, file.mime.hasPrefix("image/") else {
                return nil
            }
            return try await photoThumbnail(bytes: read(file))
        case "blob":
            let previewOnly = purpose == "library" || purpose == "selected"
            guard purpose == "timeline" || previewOnly else {
                return try await session.cachedPhotoThumbnail(blobId: id)
            }
            let token = MediaCancellation()
            return try await withTaskCancellationHandler {
                if previewOnly {
                    return try await session.derivedPhotoThumbnail(blobId: id, cancellation: token)
                }
                return try await session.visiblePhotoThumbnail(blobId: id, cancellation: token)
            } onCancel: { token.cancel() }
        default: return nil
        }
    }

    func stage(_ ids: [String], revision: String, original: Bool = false) async throws -> [StagedAttachment] {
        guard ids.count <= ImportedFile.maximumCount, ids.count == Set(ids).count else {
            throw HostFailure.invalidAttachment
        }
        var remaining = ImportedFile.maximumBytes
        var staged: [StagedAttachment] = []
        for id in ids {
            try Task.checkCancellation()
            guard let file = files[id], file.bytes <= remaining else { throw HostFailure.invalidAttachment }
            remaining -= file.bytes
            let data = try read(file)
            let item = StagedAttachment(localMessageId: revision, attachmentId: id,
                mime: file.mime, name: file.name, content: data)
            if file.photo && !original { staged.append(try await preparePhoto(photo: item)) }
            else { staged.append(item) }
        }
        return staged
    }

    func submit(_ ids: [String], revision: String,
                session: SessionHandle, bot: String?, references: String) async throws {
        let media = try await stage(ids, revision: revision)
        if let bot {
            guard references == "[]" else { throw HostFailure.invalidAttachment }
            let uploads = try await upload(media, to: session)
            try Task.checkCancellation()
            _ = try await session.sendBotComposition(botId: bot, revision: revision, uploads: uploads)
        } else {
            _ = try await session.enqueueCompositionWithHistory(revision: revision, media: media, references: references)
        }
    }

    /// Shares have their own identity. Neither path writes to the recipient's editor.
    func resolve(_ share: PendingShare, session: SessionHandle?, bot: String?, original: Bool) async throws {
        defer { share.files.forEach { release($0.id) } }
        guard let session else { return }
        guard Date().timeIntervalSince(share.created) < ShareInbox.lifetime else { throw HostFailure.unavailable }
        let media = try await stage(share.files.map(\.id), revision: share.id, original: original)
        if let bot {
            let uploads = try await upload(media, to: session)
            let draft = MessageDraft(text: share.text, attachments: uploads.map { .uploaded(blob: $0) })
            try Task.checkCancellation()
            _ = try await session.sendBotShare(botId: bot, shareId: share.id, draft: draft)
        } else {
            let draft = MessageDraft(text: share.text,
                attachments: media.map { .staged(attachmentId: $0.attachmentId) })
            let message = SendMessageInput(priority: .normal, localMessageId: share.id, draft: draft, replyTo: nil)
            _ = try await session.enqueue(input: message, media: media)
        }
    }

    private func upload(_ media: [StagedAttachment], to session: SessionHandle) async throws -> [UploadedBlob] {
        var uploads: [UploadedBlob] = []
        for item in media {
            try Task.checkCancellation()
            let token = MediaCancellation()
            let blob = try await withTaskCancellationHandler {
                try await session.uploadBotAttachment(mime: item.mime, name: item.name, sizeBytes: UInt64(item.content.count),
                    reader: UploadReader(item.content), cancellation: token)
            } onCancel: { token.cancel() }
            uploads.append(blob)
        }
        return uploads
    }

    /// Preserve the display name only inside a new, private directory.
    /// Keep the validated extension chosen for the actual file.
    func prepareExport(_ file: URL, name: String) throws -> URL {
        let directory = previews.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let manager = FileManager.default
        do {
            try manager.createDirectory(at: directory, withIntermediateDirectories: false)
            let stem = (ImportedFile.label(name) as NSString).deletingPathExtension
            let label = stem.isEmpty || stem == "." || stem == ".." ? "Roamie" : stem
            let destination = directory.appendingPathComponent(label).appendingPathExtension(file.pathExtension)
            guard destination.deletingLastPathComponent().standardizedFileURL == directory.standardizedFileURL else {
                throw HostFailure.invalidAttachment
            }
            try manager.moveItem(at: file, to: destination)
            return destination
        } catch {
            try? manager.removeItem(at: directory)
            try? manager.removeItem(at: file)
            throw error
        }
    }

    static func previewExtension(mime: String, name: String? = nil) throws -> String {
        let normalized = mime.split(separator: ";", maxSplits: 1).first
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() } ?? ""
        guard !normalized.isEmpty, let type = UTType(mimeType: normalized),
              !type.conforms(to: .executable), !type.conforms(to: .application) else {
            throw HostFailure.invalidAttachment
        }
        if let ext = type.preferredFilenameExtension {
            guard !ext.isEmpty, ext.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else {
                throw HostFailure.invalidAttachment
            }
            return ext
        }
        guard type == .data else { throw HostFailure.invalidAttachment }
        return fallbackExtension(from: name)
    }

    private static func fallbackExtension(from name: String?) -> String {
        guard let name else { return "bin" }
        let label = ImportedFile.label(name)
        let candidate = URL(fileURLWithPath: label).pathExtension.lowercased()
        guard !candidate.isEmpty, candidate.count <= 10,
              candidate.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else {
            return "bin"
        }
        if let hinted = UTType(filenameExtension: candidate),
           hinted.conforms(to: .executable) || hinted.conforms(to: .application) ||
           hinted.conforms(to: .script) || hinted.conforms(to: .bundle) ||
           hinted.conforms(to: .package) {
            return "bin"
        }
        return candidate
    }

    func photo(session: SessionHandle, kind: String, id: String, mime: String) async throws -> PreviewPhoto {
        let file = try await preview(session: session, kind: kind, id: id, mime: mime)
        do {
            let image = try PreviewPhoto(file: file)
            guard let actual = UTType(filenameExtension: file.pathExtension),
                  actual == image.type else { throw HostFailure.invalidAttachment }
            return image
        } catch {
            try? FileManager.default.removeItem(at: file)
            throw error
        }
    }

    func preview(session: SessionHandle, kind: String, id: String, mime: String,
                 name: String? = nil) async throws -> URL {
        let file = files[id]
        guard let sourceType = kind == "local" ? file?.mime : mime else {
            throw HostFailure.invalidAttachment
        }
        let ext = try Self.previewExtension(mime: sourceType, name: kind == "local" ? file?.name : name)
        let destination = previews.appendingPathComponent(UUID().uuidString).appendingPathExtension(ext)
        do {
            switch kind {
            case "local":
                guard let file else { throw HostFailure.invalidAttachment }
                try file.validate(in: imports)
                try FileManager.default.copyItem(at: file.location(in: imports), to: destination)
            case "blob":
                let token = MediaCancellation()
                let writer = try PreviewWriter(destination: destination)
                defer { writer.discard() }
                try await withTaskCancellationHandler {
                    try await session.streamViewerOriginal(blobId: id, writer: writer, cancellation: token)
                } onCancel: { token.cancel() }
                try Task.checkCancellation()
                try writer.finish()
            default: throw HostFailure.invalidAttachment
            }
            return destination
        } catch {
            try? FileManager.default.removeItem(at: destination)
            throw error
        }
    }
}
