// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import SwiftUI
import WidgetKit

@main
struct RoamieWidgetBundle: WidgetBundle {
    var body: some Widget {
        RoamieWidget()
        #if os(iOS) && !targetEnvironment(macCatalyst)
        RoamieLiveActivity()
        #endif
    }
}

private struct Entry: TimelineEntry {
    let date: Date
    let card: ConversationProgress?
}

private struct ProgressProvider: TimelineProvider {
    func placeholder(in context: Context) -> Entry { Entry(date: Date(), card: nil) }

    func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
        let date = Date()
        let card = context.isPreview ? nil : ConversationProgress.read(from: RoamieGroup.preferences, at: date)
        completion(Entry(date: date, card: card))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
        let date = Date()
        let card = ConversationProgress.read(from: RoamieGroup.preferences, at: date)
        var entries = [Entry(date: date, card: card)]
        if let card {
            let stale = card.freshUntil
            if card.running && date < stale && stale < card.expiry {
                entries.append(Entry(date: stale, card: card))
            }
            entries.append(Entry(date: card.expiry, card: nil))
        }
        completion(Timeline(entries: entries, policy: .never))
    }
}

struct ProgressFace: View {
    let size: CGFloat

    var body: some View {
        Circle().fill(.primary).overlay {
            HStack(spacing: size * 0.18) {
                Capsule().fill(.white).frame(width: size * 0.12, height: size * 0.28)
                Capsule().fill(.white).frame(width: size * 0.12, height: size * 0.28)
            }
            .blendMode(.destinationOut)
        }
        .compositingGroup()
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

struct ProgressLabel: View {
    let running: Bool
    let observed: Date?

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(observed == nil ? "Roamie" : running ? SystemText.progress : SystemText.openChat)
                .font(.headline)
            if let observed {
                Text("\(SystemText.updated) \(observed, style: .time)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Text(SystemText.openChat).font(.caption).foregroundStyle(.secondary)
            }
        }
        .minimumScaleFactor(0.8)
        .accessibilityElement(children: .combine)
    }
}

private struct ConversationWidgetView: View {
    @Environment(\.widgetFamily) private var family
    @Environment(\.colorScheme) private var systemAppearance
    let entry: Entry

    private var appearance: ColorScheme {
        switch RoamieGroup.preferences?.string(forKey: "appearance") {
        case "dark": .dark
        case "light": .light
        default: systemAppearance
        }
    }

    private var label: some View {
        let card = entry.card
        let running = card.map { $0.running && entry.date < $0.freshUntil } ?? false
        return ProgressLabel(running: running, observed: card?.observed)
    }

    @ViewBuilder private var content: some View {
        if family == .systemSmall {
            VStack(alignment: .leading, spacing: 12) {
                ProgressFace(size: 40)
                label
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else if family == .systemMedium {
            HStack(spacing: 16) {
                ProgressFace(size: 52)
                label
                Spacer(minLength: 0)
            }
        } else {
            label
        }
    }

    private var background: Color { appearance == .dark ? Color(white: 0.12) : .white }

    var body: some View {
        Group {
            if #available(iOS 17, macCatalyst 17, *) {
                content.containerBackground(for: .widget) { background }
            } else {
                content.padding().frame(maxWidth: .infinity, maxHeight: .infinity).background(background)
            }
        }
        .environment(\.colorScheme, appearance)
        .widgetURL(entry.card?.url)
    }
}

private struct RoamieWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: ConversationProgress.kind, provider: ProgressProvider()) { entry in
            ConversationWidgetView(entry: entry)
        }
        .configurationDisplayName(SystemText.trackTitle)
        .description(SystemText.trackDetail)
        #if os(iOS) && !targetEnvironment(macCatalyst)
        .supportedFamilies([.systemSmall, .systemMedium, .accessoryRectangular])
        #else
        .supportedFamilies([.systemSmall, .systemMedium])
        #endif
    }
}
