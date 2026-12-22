// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

final class TestVault: SecretVaultBridge, @unchecked Sendable {
    private let lock = NSLock()
    private var records = [String: Data]()

    func read(account: String) throws -> Data? { lock.withLock { records[account] } }
    func replace(account: String, secret: Data) throws {
        lock.withLock { records[account] = secret }
    }
    func delete(account: String) throws {
        _ = lock.withLock { records.removeValue(forKey: account) }
    }
}

@MainActor
func connectedSession(_ host: RuntimeHost) async throws -> SessionHandle {
    let runtime = try host.current()
    for _ in 0..<200 {
        if runtime.status().environment?.data == .connected,
           runtime.status().history?.synchronization == .current,
           let session = runtime.currentSession() { return session }
        try await Task.sleep(for: .milliseconds(100))
    }
    throw HostFailure.unavailable
}
