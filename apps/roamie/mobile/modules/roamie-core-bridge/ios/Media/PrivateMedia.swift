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

    func thumbnail(_ id: String) async throws -> Data? {
        guard let file = files[id], file.bytes <= 8 * 1024 * 1024, file.mime.hasPrefix("image/") else {
            return nil
        }
        return try await photoThumbnail(bytes: read(file))
    }

    func stage(_ ids: [String], revision: String, original: Bool) async throws -> [StagedAttachment] {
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

    func submit(_ ids: [String], revision: String, original: Bool,
                session: SessionHandle, thread: BotThread?) async throws {
        let media = try await stage(ids, revision: revision, original: original)
        if let thread {
            let uploads = try await upload(media, to: thread)
            _ = try await thread.sendComposition(revision: revision, uploads: uploads)
        } else {
            _ = try await session.enqueueComposition(revision: revision, media: media)
        }
    }

    /// Shares have their own identity. Neither path writes to the recipient's editor.
    func resolve(_ share: PendingShare, session: SessionHandle?, bot: String?, original: Bool) async throws {
        defer { share.files.forEach { release($0.id) } }
        guard let session else { return }
        guard Date().timeIntervalSince(share.created) < ShareInbox.lifetime else { throw HostFailure.unavailable }
        let media = try await stage(share.files.map(\.id), revision: share.id, original: original)
        if let bot {
            let thread = try await session.openBot(botId: bot)
            defer { thread.leave() }
            let uploads = try await upload(media, to: thread)
            let draft = MessageDraft(text: share.text, attachments: uploads.map { .uploaded(blob: $0) })
            let instruction = try thread.prepareInstruction(draft: draft, priority: .normal)
            _ = try await thread.sendInstruction(prepared: instruction)
        } else {
            let draft = MessageDraft(text: share.text,
                attachments: media.map { .staged(attachmentId: $0.attachmentId) })
            let message = SendMessageInput(priority: .normal, localMessageId: share.id, draft: draft, replyTo: nil)
            _ = try await session.enqueue(input: message, media: media)
        }
    }

    private func upload(_ media: [StagedAttachment], to thread: BotThread) async throws -> [UploadedBlob] {
        var uploads: [UploadedBlob] = []
        for item in media {
            try Task.checkCancellation()
            let token = MediaCancellation()
            let blob = try await withTaskCancellationHandler {
                try await thread.uploadAttachment(mime: item.mime, name: item.name, sizeBytes: UInt64(item.content.count),
                    reader: UploadReader(item.content), cancellation: token)
            } onCancel: { token.cancel() }
            uploads.append(blob)
        }
        return uploads
    }

    func photo(session: SessionHandle, kind: String, id: String, mime: String) async throws -> PreviewPhoto {
        let type = mime.split(separator: ";", maxSplits: 1).first.map(String.init) ?? ""
        let file = try await preview(session: session, kind: kind, id: id, mime: type)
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

    func preview(session: SessionHandle, kind: String, id: String, mime: String) async throws -> URL {
        let file = files[id]
        let sourceType = kind == "local" ? file?.mime : mime
        guard let sourceType, let type = UTType(mimeType: sourceType), let ext = type.preferredFilenameExtension,
              !type.conforms(to: .executable), !type.conforms(to: .application),
              ext.allSatisfy({ $0.isLetter || $0.isNumber }) else { throw HostFailure.invalidAttachment }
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
                    try await session.streamPreview(blobId: id, writer: writer, cancellation: token)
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
