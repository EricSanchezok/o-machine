// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import WidgetKit
import o_machine_roamie_ffi
#if os(iOS) && !targetEnvironment(macCatalyst)
import ActivityKit
#endif

/// The app publishes observations. The widget has neither a worker nor a network client.
@MainActor
final class ProgressCoordinator {
    private var initialized = false
    private var foreground = false
    private var last: ConversationProgress?

    var activitiesEnabled: Bool {
        #if os(iOS) && !targetEnvironment(macCatalyst)
        ActivityAuthorizationInfo().areActivitiesEnabled
        #else
        false
        #endif
    }

    func update(_ status: RuntimeStatus) {
        let next = status.progress.map { card in
            ConversationProgress(
                reference: card.reference,
                observed: Date(timeIntervalSince1970: Double(card.observedAtMs) / 1000),
                expiry: Date(timeIntervalSince1970: Double(card.expiresAtMs) / 1000),
                running: card.running
            )
        }
        let visible = status.environment?.application == .foreground
        let changed = !initialized || next != last
        guard changed || foreground != visible else { return }
        foreground = visible
        if changed {
            let defaults = RoamieGroup.preferences
            if next != nil || defaults?.data(forKey: ConversationProgress.kind) != nil {
                ConversationProgress.write(next, to: defaults)
                reloadWidgets()
            }
            last = next
            initialized = true
        }
        #if os(iOS) && !targetEnvironment(macCatalyst)
        reconcile()
        #endif
    }

    func reloadWidgets() {
        WidgetCenter.shared.reloadTimelines(ofKind: ConversationProgress.kind)
    }

    #if os(iOS) && !targetEnvironment(macCatalyst)
    private typealias Live = Activity<ProgressAttributes>
    private let startedKey = "roamie.progress.started"
    private var synchronizing = false
    private var pending = false

    private func reconcile() {
        pending = true
        guard !synchronizing else { return }
        synchronizing = true
        Task {
            defer { synchronizing = false }
            while pending {
                pending = false
                await present(last)
            }
        }
    }

    private func present(_ card: ConversationProgress?) async {
        let active = card.flatMap { $0.running && $0.expiry > Date() ? $0 : nil }
        let defaults = UserDefaults.standard
        if active == nil { defaults.removeObject(forKey: startedKey) }
        let existing = await Self.updateActivities(for: active)
        guard let active, !existing, last == card, activitiesEnabled, foreground,
              active.freshUntil > Date(), defaults.string(forKey: startedKey) != active.reference else { return }
        // A dismissed activity stays dismissed until the next observed run.
        let attributes = ProgressAttributes(reference: active.reference, expiry: active.expiry)
        let content = ActivityContent(state: ProgressAttributes.ContentState(observed: active.observed),
                                      staleDate: active.freshUntil)
        if (try? Live.request(attributes: attributes, content: content, pushType: nil)) != nil {
            defaults.set(active.reference, forKey: startedKey)
        }
    }

    // Activity instances are not Sendable. Keep them on the executor that awaits their updates.
    private nonisolated static func updateActivities(for active: ConversationProgress?) async -> Bool {
        var retained = false
        for activity in Live.activities {
            guard let active, activity.attributes.reference == active.reference, !retained else {
                await activity.end(nil, dismissalPolicy: .immediate)
                continue
            }
            retained = true
            let state = ProgressAttributes.ContentState(observed: active.observed)
            if activity.content.state != state {
                await activity.update(ActivityContent(state: state, staleDate: active.freshUntil))
            }
        }
        return retained
    }
    #endif
}
