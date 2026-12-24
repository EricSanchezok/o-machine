// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import ImageIO
import UniformTypeIdentifiers
import o_machine_roamie_ffi

@main
struct MediaProbe {
    static func main() async throws {
        checkPhotoDisplay()
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? manager.removeItem(at: root) }
        let now = Date()
        let queue = try ShareInbox(root: root.appendingPathComponent("inbox"))
        let media = try PrivateMedia(caches: root)
        let source = root.appendingPathComponent("sample.txt")
        let content = Data("A temporary, synthetic attachment".utf8)
        try content.write(to: source)
        try expectRejected { _ = try PhotoDecoder.inspect(source) }
        try await checkOriginals(in: root, media: media)
        defer { try? manager.removeItem(at: source) }

        let work = try queue.begin()
        let file = try ImportedFile.copy(source, to: work, name: "../nested\\item\u{202e}.txt",
                                         photo: false, remaining: content.count)
        precondition(file.name == "item.txt")
        let partial = try queue.claim()
        precondition(partial == nil)
        try expectRejected {
            _ = try ImportedFile.copy(source, to: work, photo: false, remaining: content.count - 1)
        }
        let contents = ShareContents(text: "Draft", files: [file], created: now)
        try expectRejected {
            try ShareContents(text: "om://p/test", files: [file], created: now).validate(in: work, now: now)
        }
        try expectRejected {
            try ShareContents(text: "", files: [file, file], created: now).validate(in: work, now: now)
        }
        try expectRejected {
            try ShareContents(text: "", files: [], created: now).validate(in: work, now: now)
        }
        try queue.publish(contents, from: work)
        let claim = try queue.claim()
        guard let claim else { throw ImportFailure.invalid }
        let second = try queue.claim()
        precondition(second == nil && claim.contents == contents)
        let items = try await media.accept(claim)
        precondition(items.count == 1 && !manager.fileExists(atPath: claim.directory.path))
        let id = items[0].id
        let revision = localIdentifier()
        let first = try await media.stage([id], revision: revision, original: false)
        precondition(first.count == 1 && first[0].content == content && first[0].localMessageId == revision)
        precondition(first[0].attachmentId == id)
        do {
            _ = try await media.stage([id, id], revision: revision, original: true)
            fatalError("Accepted a duplicate file")
        } catch HostFailure.invalidAttachment {}
        await media.release(id)
        do {
            _ = try await media.stage([id], revision: revision, original: true)
            fatalError("Released a file twice")
        } catch HostFailure.invalidAttachment {}
        print("Partial publication, one-shot claims, draft isolation and cancellation passed")

        let stale = try queue.begin()
        try queue.publish(ShareContents(text: "Expired", files: [], created: now), from: stale)
        let expired = try queue.claim(now: now.addingTimeInterval(ShareInbox.lifetime + 60))
        precondition(expired == nil)
        let link = root.appendingPathComponent("ref")
        try manager.createSymbolicLink(at: link, withDestinationURL: source)
        try expectRejected { _ = try ImportedFile.copy(link, to: root, photo: false, remaining: 2048) }
        let altered = try queue.begin()
        let lost = try ImportedFile.copy(source, to: altered, photo: false, remaining: 2048)
        try queue.publish(ShareContents(text: "", files: [lost], created: Date()), from: altered)
        let ready = altered.deletingPathExtension().appendingPathExtension("ready")
        try manager.removeItem(at: lost.location(in: ready))
        try manager.createSymbolicLink(at: lost.location(in: ready), withDestinationURL: source)
        try expectRejected { _ = try queue.claim() }
        let untouched = try Data(contentsOf: source)
        precondition(untouched == content)
        print("Expired, oversized, replaced and symbolic file inputs were rejected")
        try await checkProviders(in: root)
        try checkStreams(root: root, content: content)
        checkFileExports()
    }

    static func checkFileExports() {
        for (mime, name, suffix) in [
            (" Text/Plain ; charset=utf-8 ", "notes.html", "txt"),
            ("application/pdf; name=report.pdf", "PDF 文档", "pdf"),
            ("application/octet-stream; name=x", "../nested\\report.CSV", "csv"),
            ("application/octet-stream", "report.html", "bin"),
            ("application/octet-stream", "run.sh", "bin"),
            ("application/octet-stream", "setup.exe", "bin"),
        ] {
            guard case .useType(_, let actual) = fileExport(mime: mime, label: ImportedFile.label(name))
            else { fatalError("Missing document type") }
            precondition(actual == suffix)
        }
        for blocked in ["application/x-mach-binary", "application/x-msdos-program", "application/x-sh"] {
            precondition(fileExport(mime: blocked, label: "safe.txt") == nil)
        }
        precondition(fileExport(mime: " Image/Heif ; q=1", label: "photo.jpg") == .inspectImage)
        print("Native exports share MIME, fallback and executable rules")
    }

    static func checkProviders(in root: URL) async throws {
        let words = NSItemProvider(object: "Read this" as NSString)
        let link = NSItemProvider(object: URL(string: "https://example.org/article")! as NSURL)
        let result = try await ItemImport.collect([words, link], in: root, photosOnly: false)
        precondition(result.text == "Read this\nhttps://example.org/article" && result.files.isEmpty)
        let credential = NSItemProvider(object: "om://p/test" as NSString)
        do {
            _ = try await ItemImport.collect([credential], in: root, photosOnly: false)
            fatalError("Accepted a ticket as share text")
        } catch ImportFailure.invalid {}
        print("NSItemProvider text, web URL and private-link filtering passed")
    }

    static func checkStreams(root: URL, content: Data) throws {
        let reader = UploadReader(content)
        let target = root.appendingPathComponent("preview.txt")
        let writer = try OriginalWriter(destination: target)
        let total = UInt64(content.count)
        try expectRejected { try writer.write(offset: 1, totalBytes: total, bytes: content) }
        var position: UInt64 = 0
        while true {
            let chunk = try reader.read(maxBytes: 3)
            if chunk.isEmpty { break }
            try writer.write(offset: position, totalBytes: total, bytes: chunk)
            position += UInt64(chunk.count)
        }
        try writer.finish()
        try expectRejected { try writer.write(offset: 0, totalBytes: total, bytes: content) }
        let result = try Data(contentsOf: target)
        precondition(result == content)
        let partial = try OriginalWriter(destination: root.appendingPathComponent("partial"))
        try partial.write(offset: 0, totalBytes: total, bytes: content.prefix(3))
        try expectRejected { try partial.finish() }
        print("Streaming upload and complete, out-of-order and truncated previews passed")
    }

    static func checkPhotoDisplay() {
        let tile = ["generation": "1", "kind": "blob", "id": "photo", "rendition": "thumbnail"]
        var renewed = tile
        renewed["generation"] = "2"
        precondition(canKeepDisplayedPhoto(tile, tile))
        precondition(!canKeepDisplayedPhoto(tile, renewed))
        for rendition in ["thumbnail", "viewer", "original"] {
            var before = tile
            before["displayPairing"] = "a"
            before["rendition"] = rendition
            var after = before
            after["generation"] = "2"
            precondition(canKeepDisplayedPhoto(before, after) == (rendition != "original"))
            precondition(!canKeepDisplayedPhoto(before, nil))
            var replaced = after
            replaced["displayPairing"] = "b"
            precondition(!canKeepDisplayedPhoto(before, replaced))
            replaced = after
            replaced["id"] = "other"
            precondition(!canKeepDisplayedPhoto(before, replaced))
            before["kind"] = "local"
            after["kind"] = "local"
            precondition(!canKeepDisplayedPhoto(before, after))
        }
    }

    static func checkOriginals(in root: URL, media: PrivateMedia) async throws {
        let file = root.appendingPathComponent("panorama.png")
        guard let context = CGContext(
            data: nil, width: 4_096, height: 32, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ), let source = context.makeImage(),
           let output = CGImageDestinationCreateWithURL(file as CFURL, UTType.png.identifier as CFString, 1, nil)
        else { fatalError("Unable to create a test photo") }
        CGImageDestinationAddImage(output, source, nil)
        precondition(CGImageDestinationFinalize(output))
        let bytes = try Data(contentsOf: file)
        let inbox = try ShareInbox(root: root.appendingPathComponent("mixed-photo-inbox"))
        let incoming = try inbox.begin()
        var picks: [ImportedFile] = []
        for (mime, photo) in [("Image/JPEG", true), ("image/jpeg", false), ("Image/HEIC", true)] {
            let original = try ImportedFile.copy(file, to: incoming, type: .jpeg, photo: photo, remaining: bytes.count)
            picks.append(ImportedFile(key: original.key, name: original.name, mime: mime, bytes: bytes.count,
                                      photo: photo && mime != "Image/HEIC", requestedPhotoOptimization: photo))
        }
        try inbox.publish(ShareContents(text: "", files: picks, created: Date()), from: incoming)
        guard let batch = try inbox.claim() else { throw ImportFailure.invalid }
        let imported = try await media.accept(batch)
        precondition(imported.map { $0.file.photo } == [true, false, true])
        precondition(imported.allSatisfy { $0.file.mime == "image/png" })
        for item in imported {
            let staged = try await media.stage([item.id], revision: localIdentifier(), original: true)
            precondition(staged.first?.content == bytes)
            await media.release(item.id)
        }
        let derivatives = try await PhotoDecoder.preview(bytes)
        precondition(derivatives.width == 1280 && derivatives.height == 10)
        let temporary = root.appendingPathComponent("RoamieAttachments/previews", isDirectory: true)
        let orphan = temporary.appendingPathComponent("interrupted.pdf")
        let interruptedShare = temporary.appendingPathComponent("interrupted-share", isDirectory: true)
        try bytes.write(to: orphan)
        try FileManager.default.createDirectory(at: interruptedShare, withIntermediateDirectories: false)
        try bytes.write(to: interruptedShare.appendingPathComponent("file.png"))
        let published: URL
        do {
            let photo = try await media.makeOriginal(name: "../panorama.jpg", mime: " Image/JPEG ; test=1") { url in
                try bytes.write(to: url)
                await media.sweepTemporary()
                precondition(FileManager.default.fileExists(atPath: url.path))
            }
            published = photo.file
            precondition(published.lastPathComponent == "panorama.png" && photo.imageType == .png)
            precondition(!FileManager.default.fileExists(atPath: orphan.path))
            precondition(!FileManager.default.fileExists(atPath: interruptedShare.path))
            await media.sweepTemporary()
            let decoded = try await PhotoDecoder.original(photo)
            precondition(decoded.width == 2048 && decoded.height == 16)
            let copied = try await photo.copyData()
            precondition(copied == bytes)
        }
        for _ in 0..<200 where FileManager.default.fileExists(atPath: published.path) {
            try await Task.sleep(for: .milliseconds(5))
        }
        precondition(!FileManager.default.fileExists(atPath: published.path))
        let rawURL: URL
        do {
            let unrecognized = Data("plain text".utf8)
            let raw = try await media.makeOriginal(name: "image.txt", mime: "image/png") { url in
                try unrecognized.write(to: url)
            }
            precondition(raw.imageType == nil && raw.file.pathExtension == "bin")
            let exportedData = try await raw.copyData()
            precondition(exportedData == unrecognized)
            rawURL = raw.file
        }
        for _ in 0..<200 where FileManager.default.fileExists(atPath: rawURL.path) {
            try await Task.sleep(for: .milliseconds(5))
        }
        do {
            _ = try await media.makeOriginal(name: "image.txt", mime: " image/png", requireImage: true) { url in
                try Data("plain text".utf8).write(to: url)
            }
            fatalError("Malformed image accepted")
        } catch HostFailure.invalidAttachment {}
        do {
            _ = try await media.makeOriginal(name: "image.png", mime: "text/plain", requireImage: true) { _ in
                fatalError("Copied a non-image")
            }
            fatalError("Copied a non-image")
        } catch HostFailure.invalidAttachment {}
        do {
            _ = try await media.makeOriginal(name: "interrupted", mime: "application/pdf") { url in
                try bytes.write(to: url)
                throw CancellationError()
            }
            fatalError("Published incomplete original")
        } catch is CancellationError {}
        let remaining = try FileManager.default.contentsOfDirectory(atPath: temporary.path)
        precondition(remaining.isEmpty)
        try bytes.write(to: orphan)
        let restarted = try PrivateMedia(caches: root)
        precondition(!FileManager.default.fileExists(atPath: orphan.path))
        let name = String(repeating: "🚁", count: 65) + ".sh"
        let document = try await restarted.makeOriginal(name: name, mime: "text/plain") { url in
            try Data("Document".utf8).write(to: url)
        }
        let expected = String(repeating: "🚁", count: 50) + ".txt"
        precondition(document.file.lastPathComponent == expected)
        let heic = NSMutableData()
        if let encoder = CGImageDestinationCreateWithData(heic, UTType.heic.identifier as CFString, 1, nil) {
            CGImageDestinationAddImage(encoder, source, nil)
            if CGImageDestinationFinalize(encoder) {
                let data = heic as Data
                let type = detectImageType(prefix: Data(data.prefix(32)))
                precondition(type?.mime == "image/heic" && type?.suffix == "heic")
                let draft = try await photoThumbnail(bytes: data)
                precondition(draft != nil)
                let actual = try await restarted.makeOriginal(name: "test.heif", mime: "image/heif") { url in
                    try data.write(to: url)
                }
                precondition(actual.imageType == .heic && actual.file.pathExtension == "heic")
                let checked = try await PhotoDecoder.compatibleOriginal(actual.file)
                let fallback = try await PhotoDecoder.preview(checked.preview)
                precondition(checked.type == .heic && fallback.width == 1280)
                let queue = try ShareInbox(root: root.appendingPathComponent("photo-inbox"))
                let work = try queue.begin()
                let imported = try ImportedFile.copy(actual.file, to: work, name: "camera.jpg",
                                                     type: .jpeg, photo: true, remaining: data.count)
                try queue.publish(ShareContents(text: "", files: [imported], created: Date()), from: work)
                guard let claim = try queue.claim() else { throw ImportFailure.invalid }
                let photos = try await restarted.accept(claim)
                precondition(photos.count == 1 && photos[0].file.mime == "image/heic" && !photos[0].file.photo)
                let staged = try await restarted.stage([photos[0].id], revision: localIdentifier(), original: false)
                precondition(staged[0].content == data)
                await restarted.release(photos[0].id)
                print("HEIC bytes declared as HEIF retain their decoded type")
            }
        }
        print("Corrected image type, bounded decoding, interrupted exports and active-file protection passed")
    }

    static func expectRejected(_ body: () throws -> Void) throws {
        do { try body() }
        catch is ImportFailure { return }
        catch is MediaIoFailure { return }
        catch HostFailure.invalidAttachment { return }
        fatalError("Invalid import accepted")
    }
}
