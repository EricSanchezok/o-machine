// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import Security
#if canImport(o_machine_roamie_ffi)
import o_machine_roamie_ffi
#endif

/// The host supplies the same entitlement-backed access group in the app and its extensions.
final class KeychainSecretVault: SecretVaultBridge {
    private let accessGroup: String?

    init(accessGroup: String? = nil) {
        self.accessGroup = accessGroup
    }

    func read(account: String) throws -> Data? {
        var query = identity(account)
        query[kSecReturnData] = true
        query[kSecMatchLimit] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecItemNotFound { return nil }
        try check(status)
        guard let bytes = item as? Data, !bytes.isEmpty else {
            throw VaultFailure.InvalidCredential
        }
        return bytes
    }

    func replace(account: String, secret: Data) throws {
        guard !secret.isEmpty else { throw VaultFailure.InvalidCredential }
        let query = identity(account)
        let changes: [CFString: Any] = [
            kSecValueData: secret,
            kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        let status = SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        if status == errSecItemNotFound {
            let item = query.merging(changes) { _, new in new }
            try check(SecItemAdd(item as CFDictionary, nil))
        } else {
            try check(status)
        }
    }

    func delete(account: String) throws {
        let status = SecItemDelete(identity(account) as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private func identity(_ account: String) -> [CFString: Any] {
        var query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: "dev.omachine.roamie.credentials",
            kSecAttrAccount: account,
            kSecAttrSynchronizable: false
        ]
        if let accessGroup { query[kSecAttrAccessGroup] = accessGroup }
        return query
    }

    private func check(_ status: OSStatus) throws {
        switch status {
        case errSecSuccess: return
        case errSecInteractionNotAllowed: throw VaultFailure.Locked
        case errSecDecode: throw VaultFailure.InvalidCredential
        default: throw VaultFailure.Unavailable
        }
    }
}
