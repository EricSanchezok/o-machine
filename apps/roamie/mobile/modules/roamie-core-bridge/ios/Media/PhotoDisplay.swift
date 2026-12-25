// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Display continuity never grants a read. Drafts belong to one generation.
// Only the open viewer receives a credential-specific pairing for verified blobs.
func canKeepDisplayedPhoto(_ previous: [String: String]?, _ source: [String: String]?) -> Bool {
    let pairing = source?["displayPairing"]
    guard let previous, let source, previous["id"] == source["id"],
          previous["kind"] == source["kind"], previous["rendition"] == source["rendition"],
          previous["displayPairing"] == pairing else { return false }
    let samePairing = pairing?.isEmpty == false && source["kind"] == "blob"
    switch source["rendition"] {
    case "thumbnail": return samePairing || previous["generation"] == source["generation"]
    case "viewer": return samePairing
    default: return false
    }
}
