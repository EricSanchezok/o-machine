// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

enum StorageLocation {
    static func runtime(support: URL, caches: URL) throws -> StorageDirectories {
        let durable = try privateRoot(support, name: "Roamie")
        let transient = try privateRoot(caches, name: "RoamieMedia")
        return StorageDirectories(
            dataDirectory: durable + "/data",
            cacheDirectory: transient + "/objects",
            logDirectory: durable + "/logs"
        )
    }

    /// SQLite validates each ancestor. Resolve the container's /var alias first.
    static func privateRoot(_ base: URL, name: String) throws -> String {
        var root = base.appendingPathComponent(name, isDirectory: true)
        var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        #if os(iOS)
        attributes[.protectionKey] = FileProtectionType.completeUntilFirstUserAuthentication
        #endif
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true, attributes: attributes)
        guard try root.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink != true else {
            throw HostFailure.storage
        }
        var excluded = URLResourceValues()
        excluded.isExcludedFromBackup = true
        try root.setResourceValues(excluded)
        guard let full = realpath(root.path, nil) else { throw HostFailure.storage }
        defer { free(full) }
        return String(cString: full)
    }
}
