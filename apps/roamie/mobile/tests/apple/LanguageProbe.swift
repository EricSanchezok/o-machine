// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

@main
enum LanguageProbe {
    static func main() throws {
        let fixture = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../shared/languages.tsv")
        let cases = try String(contentsOf: fixture, encoding: .utf8).split(separator: "\n").dropFirst()
        precondition(!cases.isEmpty)
        for row in cases {
            let fields = row.split(separator: "\t").map(String.init)
            let languages = fields[1].components(separatedBy: ",")
            let chinese = RoamieGroup.prefersSimplifiedChinese(fields[0], languages: languages)
            precondition(chinese == (fields[2] == "zh-Hans"), String(row))
        }
        precondition(SystemText.notificationVerification != SystemText.notification)
        print("App and extension language preferences passed")
    }
}
