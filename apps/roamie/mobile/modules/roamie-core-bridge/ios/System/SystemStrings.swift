// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

/// Minimal shared presentation preferences. Extensions have no pairing vault or connection.
enum RoamieGroup {
    static let identifier = "group.dev.omachine.roamie"
    static var preferences: UserDefaults? { UserDefaults(suiteName: identifier) }

    static var simplifiedChinese: Bool {
        prefersSimplifiedChinese(preferences?.string(forKey: "language"), languages: Locale.preferredLanguages)
    }

    // Keep system extensions and the mobile language selector in agreement.
    static func prefersSimplifiedChinese(_ preference: String?, languages: [String]) -> Bool {
        if preference == "zh-Hans" { return true }
        if preference == "en" { return false }
        for language in languages {
            let parts = language.lowercased().split { $0 == "-" || $0 == "_" }
            if parts.first == "en" { return false }
            if parts.first == "zh", parts.count == 1 || ["hans", "cn", "sg"].contains(parts[1]) {
                return true
            }
        }
        return false
    }
}

/// System views can be presented before the JavaScript bundle is running.
enum SystemText {
    private static func local(_ english: String, _ chinese: String) -> String {
        RoamieGroup.simplifiedChinese ? chinese : english
    }

    static var done: String { local("Done", "完成") }
    static var cancel: String { local("Cancel", "取消") }
    static var scan: String { local("Scan pairing code", "扫描配对码") }
    static var scanHint: String { local("Point the camera at the pairing code.", "将镜头对准配对码。") }
    static var loading: String { local("Preparing share…", "正在准备分享…") }
    static var shareTitle: String { local("Share with Roamie", "分享到 Roamie") }
    static var saveShare: String { local("Save for review", "暂存到 Roamie") }
    static var shareHint: String {
        local("Choose a recipient and confirm in Roamie before anything is sent.",
              "打开 Roamie 选择收件人，确认后才会发送。")
    }
    static var saved: String { local("Ready to review", "已暂存") }
    static var nextStep: String {
        local("Open Roamie within 15 minutes to review this share and choose a recipient.",
              "请在 15 分钟内打开 Roamie，检查内容并选择收件人。")
    }
    static var unavailable: String { local("Couldn’t prepare this share", "无法准备这次分享") }
    static var importHint: String {
        local("Try text, a web link or up to 8 files totaling 50 MB.", "请分享文字、网页链接或最多 8 个文件，合计不超过 50 MB。")
    }
    static var notification: String { local("New activity in Roamie", "Roamie 有新动态") }
    static var notificationVerification: String {
        local("Tap to finish turning on notifications", "点按完成通知验证")
    }
    static var progress: String { local("In progress", "处理中") }
    static var openChat: String { local("Open chat", "打开对话") }
    static var trackTitle: String { local("Conversation progress", "对话进度") }
    static var trackDetail: String {
        local("Open Roamie or check the last update for a conversation you track.",
              "打开 Roamie，或查看跟进中的对话上次确认的状态。")
    }
    static var open: String { local("Open Roamie", "打开 Roamie") }
    static var updated: String { local("Last updated", "上次更新") }
}
