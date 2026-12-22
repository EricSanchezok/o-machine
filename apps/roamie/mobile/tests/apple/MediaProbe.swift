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
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? manager.removeItem(at: root) }
        let now = Date()
        let queue = try ShareInbox(root: root.appendingPathComponent("inbox"))
        let media = try PrivateMedia(caches: root)
        let source = root.appendingPathComponent("sample.txt")
        let content = Data("A temporary, synthetic attachment".utf8)
        try content.write(to: source)
        try expectRejected { _ = try PreviewPhoto(file: source) }
        try await checkPreviewImage(in: root)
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
        try checkPreviewExtensions()
    }

    static func checkPreviewExtensions() throws {
        let cases: [(String, String?, String)] = [
            ("text/plain; charset=utf-8", nil, "txt"),
            (" Text/Plain ; charset=utf-8 ", nil, "txt"),
            ("application/pdf; name=report.pdf", nil, "pdf"),
            ("application/octet-stream", nil, "bin"),
            ("application/octet-stream; name=x", "../nested\\report.CSV", "csv"),
            ("application/octet-stream", "README", "bin"),
            ("application/octet-stream", "odd.a-b", "bin"),
            ("application/octet-stream", "run.sh", "bin"),
            ("application/octet-stream", "evil.app", "bin"),
            ("application/octet-stream", "setup.exe", "bin"),
        ]
        for (mime, name, expected) in cases {
            let actual = try PrivateMedia.previewExtension(mime: mime, name: name)
            precondition(actual == expected, "Expected \(expected) for \(mime) / \(name ?? "nil"), got \(actual)")
        }
        for blocked in ["application/x-mach-binary", "application/x-msdos-program", "application/x-sh"] {
            try expectRejected { _ = try PrivateMedia.previewExtension(mime: blocked, name: "safe.txt") }
        }
        print("Parameterized MIME types, octet-stream fallbacks and executable rejections passed")
    }

    @MainActor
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
        let writer = try PreviewWriter(destination: target)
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
        let partial = try PreviewWriter(destination: root.appendingPathComponent("partial"))
        try partial.write(offset: 0, totalBytes: total, bytes: content.prefix(3))
        try expectRejected { try partial.finish() }
        print("Streaming upload and complete, out-of-order and truncated previews passed")
    }

    static func checkPreviewImage(in root: URL) async throws {
        let file = root.appendingPathComponent("panorama.png")
        guard let context = CGContext(
            data: nil, width: 4_096, height: 32, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ), let source = context.makeImage(),
           let output = CGImageDestinationCreateWithURL(file as CFURL, UTType.png.identifier as CFString, 1, nil)
        else { fatalError("Unable to create a test photo") }
        CGImageDestinationAddImage(output, source, nil)
        precondition(CGImageDestinationFinalize(output))
        let preview = try PreviewPhoto(file: file)
        let decoded = try await preview.decode()
        precondition(decoded.width == 2_048 && decoded.height == 16)
        let copied = try await preview.copyData()
        let original = try Data(contentsOf: file)
        precondition(preview.type == .png && copied == original)
        print("Bounded photo preview and original export passed")
    }

    static func expectRejected(_ body: () throws -> Void) throws {
        do { try body() }
        catch is ImportFailure { return }
        catch is MediaIoFailure { return }
        catch HostFailure.invalidAttachment { return }
        fatalError("Invalid import accepted")
    }
}
