// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

struct ShareContents: Codable, Sendable, Equatable {
    let text: String
    let files: [ImportedFile]
    let created: Date

    func validate(in directory: URL, now: Date) throws {
        guard created <= now.addingTimeInterval(60),
              created > now.addingTimeInterval(-ShareInbox.lifetime) else { throw ImportFailure.expired }
        guard text.utf16.count <= 60_000, !text.localizedCaseInsensitiveContains("om://p/"),
              files.count <= ImportedFile.maximumCount, Set(files.map(\.key)).count == files.count,
              !files.isEmpty || !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw ImportFailure.invalid
        }
        var remaining = ImportedFile.maximumBytes
        for file in files {
            guard file.bytes > 0, file.bytes <= remaining else { throw ImportFailure.tooLarge }
            try file.validate(in: directory)
            remaining -= file.bytes
        }
    }
}

struct ImportBatch: Sendable {
    let contents: ShareContents
    let directory: URL

    func discard() { try? FileManager.default.removeItem(at: directory) }
}

/// One immutable directory per transfer. Both processes use same-volume renames.
/// A killed extension cannot publish a partial share, and a killed reader cannot
/// expose the same share to a second launch. No session or recipient lives here.
struct ShareInbox: Sendable {
    static let lifetime: TimeInterval = 15 * 60
    private static let manifest = "contents.json"
    private let root: URL

    static func applicationGroup() throws -> ShareInbox {
        guard let group = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: RoamieGroup.identifier
        ) else { throw ImportFailure.unavailable }
        return try ShareInbox(root: group.appendingPathComponent("Library/Caches/Incoming", isDirectory: true))
    }

    init(root: URL) throws {
        self.root = root
        try Self.makePrivate(root)
    }

    private static func makePrivate(_ directory: URL) throws {
        var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        #if os(iOS)
        attributes[.protectionKey] = FileProtectionType.complete
        #endif
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                 attributes: attributes)
        let info = try directory.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
        guard info.isDirectory == true, info.isSymbolicLink != true else { throw ImportFailure.invalid }
    }

    func begin(now: Date = Date()) throws -> URL {
        guard try waiting(now: now).count < 4 else { throw ImportFailure.tooLarge }
        let directory = root.appendingPathComponent(UUID().uuidString).appendingPathExtension("writing")
        try Self.makePrivate(directory)
        return directory
    }

    func publish(_ contents: ShareContents, from directory: URL, now: Date = Date()) throws {
        guard directory.pathExtension == "writing",
              directory.deletingLastPathComponent().standardizedFileURL.path == root.standardizedFileURL.path,
              UUID(uuidString: directory.deletingPathExtension().lastPathComponent) != nil else {
            throw ImportFailure.invalid
        }
        try contents.validate(in: directory, now: now)
        let file = directory.appendingPathComponent(Self.manifest)
        try JSONEncoder().encode(contents).write(to: file, options: .atomic)
        try FileManager.default.moveItem(at: directory,
            to: directory.deletingPathExtension().appendingPathExtension("ready"))
    }

    func claim(now: Date = Date()) throws -> ImportBatch? {
        for entry in try waiting(now: now) {
            let directory = entry.deletingPathExtension().appendingPathExtension("claimed")
            do { try FileManager.default.moveItem(at: entry, to: directory) }
            catch CocoaError.fileNoSuchFile { continue }
            do {
                let file = try ImportedFile.openRegular(directory.appendingPathComponent(Self.manifest),
                                                       limit: 512 * 1024)
                defer { try? file.close() }
                guard let data = try file.read(upToCount: 512 * 1024) else { throw ImportFailure.invalid }
                let contents = try JSONDecoder().decode(ShareContents.self, from: data)
                try contents.validate(in: directory, now: now)
                return ImportBatch(contents: contents, directory: directory)
            } catch {
                try? FileManager.default.removeItem(at: directory)
                throw error
            }
        }
        return nil
    }

    private func waiting(now: Date) throws -> [URL] {
        let keys: Set<URLResourceKey> = [.contentModificationDateKey, .isDirectoryKey, .isSymbolicLinkKey]
        let entries = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: Array(keys))
        var ready: [(URL, Date)] = []
        for url in entries {
            guard ["writing", "ready", "claimed"].contains(url.pathExtension),
                  UUID(uuidString: url.deletingPathExtension().lastPathComponent) != nil,
                  let info = try? url.resourceValues(forKeys: keys),
                  info.isSymbolicLink != true, info.isDirectory == true,
                  let date = info.contentModificationDate else { continue }
            if date < now.addingTimeInterval(-Self.lifetime) {
                try? FileManager.default.removeItem(at: url)
            } else if url.pathExtension == "ready" {
                ready.append((url, date))
            }
        }
        return ready.sorted { $0.1 < $1.1 }.map(\.0)
    }
}
