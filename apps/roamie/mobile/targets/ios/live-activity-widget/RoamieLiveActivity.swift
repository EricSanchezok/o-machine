// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#if os(iOS) && !targetEnvironment(macCatalyst)
import ActivityKit
import SwiftUI
import WidgetKit

struct RoamieLiveActivity: Widget {
    private func card(_ context: ActivityViewContext<ProgressAttributes>) -> ConversationProgress {
        ConversationProgress(reference: context.attributes.reference, observed: context.state.observed,
                             expiry: context.attributes.expiry, running: !context.isStale)
    }

    var body: some WidgetConfiguration {
        ActivityConfiguration(for: ProgressAttributes.self) { context in
            let update = card(context)
            HStack(spacing: 16) {
                ProgressFace(size: 40)
                ProgressLabel(running: update.running, observed: update.observed)
                Spacer(minLength: 0)
            }
            .padding()
            .widgetURL(update.url)
        } dynamicIsland: { context in
            let update = card(context)
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) { ProgressFace(size: 32) }
                DynamicIslandExpandedRegion(.center) {
                    ProgressLabel(running: update.running, observed: update.observed)
                }
            } compactLeading: {
                ProgressFace(size: 22)
            } compactTrailing: {
                Image(systemName: update.running ? "ellipsis" : "clock")
                    .accessibilityLabel(Text(update.running ? SystemText.progress : SystemText.updated))
            } minimal: {
                ProgressFace(size: 20)
            }
            .widgetURL(update.url)
        }
    }
}
#endif
