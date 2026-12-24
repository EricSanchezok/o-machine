// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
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
    private let originals: URL
    private var activeOriginals = Set<String>()
    private var files: [String: ImportedFile] = [:]

    init(caches: URL) throws {
        let directory = try StorageLocation.privateRoot(caches, name: "RoamieAttachments")
        let root = URL(fileURLWithPath: directory, isDirectory: true)
        imports = root.appendingPathComponent("files", isDirectory: true)
        originals = root.appendingPathComponent("previews", isDirectory: true)
        let manager = FileManager.default
        let cutoff = Date(timeIntervalSinceNow: -24 * 3600)
        for folder in [imports, originals] {
            try manager.createDirectory(at: folder, withIntermediateDirectories: true,
                                        attributes: [.posixPermissions: 0o700])
            for item in try manager.contentsOfDirectory(at: folder,
                                                       includingPropertiesForKeys: [.contentModificationDateKey]) {
                let date = try? item.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
                if folder == originals || (date ?? .distantPast) < cutoff {
                    try? manager.removeItem(at: item)
                }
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
            for imported in batch.contents.files {
                let file = try identifyImage(imported, in: batch.directory)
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

    // The share extension does not link the core. Reconcile picker hints
    // in the containing app before publishing any selection to the draft.
    private func identifyImage(_ file: ImportedFile, in directory: URL) throws -> ImportedFile {
        var mime = file.mime.lowercased()
        var canOptimizeUpload = false
        if mime.hasPrefix("image/") || mime == "application/octet-stream" {
            let input = try ImportedFile.openRegular(file.location(in: directory), limit: file.bytes)
            defer { try? input.close() }
            if let prefix = try input.read(upToCount: 32), let detected = detectImageType(prefix: prefix) {
                mime = detected.mime
                canOptimizeUpload = detected.canOptimizeUpload
            }
        }
        let requested = file.requestedPhotoOptimization ?? file.photo
        return ImportedFile(key: file.key, name: file.name, mime: mime, bytes: file.bytes,
                            photo: requested && canOptimizeUpload)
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

    func thumbnail(session: SessionHandle, kind: String, id: String, policy: String?) async throws -> Data? {
        switch kind {
        case "local":
            guard let file = files[id], file.bytes <= PhotoDecoder.maxLocalPhotoBytes, file.mime.hasPrefix("image/") else {
                return nil
            }
            return try await photoThumbnail(bytes: read(file))
        case "blob":
            guard policy == "allowOriginal" || policy == "derived" else {
                return try await session.cachedPhotoThumbnail(blobId: id)
            }
            let token = MediaCancellation()
            return try await withTaskCancellationHandler {
                if policy == "derived" {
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
            _ = try await session.enqueueComposition(revision: revision, media: media, referencesJson: references)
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

    /// Only the short-lived working copies belong here. Local drafts live under imports.
    func sweepTemporary() {
        let manager = FileManager.default
        guard let items = try? manager.contentsOfDirectory(at: originals, includingPropertiesForKeys: nil) else { return }
        for item in items where !activeOriginals.contains(item.lastPathComponent) {
            try? manager.removeItem(at: item)
        }
    }

    private func discardOriginal(_ directory: URL) {
        activeOriginals.remove(directory.lastPathComponent)
        try? FileManager.default.removeItem(at: directory)
    }

    /// Protect the whole directory before suspending to receive bytes. A foreground sweep
    /// must spare partial writes and open viewers without keeping abandoned plaintext.
    func makeOriginal(name: String, mime: String, requireImage: Bool = false,
                      write: @Sendable (URL) async throws -> Void) async throws -> OriginalFile {
        let label = ImportedFile.label(name)
        guard let export = fileExport(mime: mime, label: label), !requireImage || export == .inspectImage else {
            throw HostFailure.invalidAttachment
        }
        let directory = originals.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        activeOriginals.insert(directory.lastPathComponent)
        do {
            let staged = directory.appendingPathComponent(".partial")
            try await write(staged)
            try Task.checkCancellation()
            return try await OriginalFile(staged: staged, label: label, export: export, requireImage: requireImage) { [self] in
                Task { await discardOriginal(directory) }
            }
        } catch {
            discardOriginal(directory)
            throw error
        }
    }

    func original(session: SessionHandle, kind: String, id: String, mime: String,
                  name: String, requireImage: Bool = false) async throws -> OriginalFile {
        switch kind {
        case "local":
            guard let file = files[id] else { throw HostFailure.invalidAttachment }
            let folder = imports
            return try await makeOriginal(name: file.name, mime: file.mime, requireImage: requireImage) { target in
                try file.validate(in: folder)
                try FileManager.default.copyItem(at: file.location(in: folder), to: target)
            }
        case "blob":
            return try await makeOriginal(name: name, mime: mime, requireImage: requireImage) { target in
                let token = MediaCancellation()
                let writer = try OriginalWriter(destination: target)
                defer { writer.discard() }
                try await withTaskCancellationHandler {
                    try await session.streamViewerOriginal(blobId: id, writer: writer, cancellation: token)
                } onCancel: { token.cancel() }
                try writer.finish()
            }
        default: throw HostFailure.invalidAttachment
        }
    }
}
