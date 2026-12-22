// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import SwiftUI
import UIKit

/// The extension produces a local handoff only. Recipient selection and all
/// authenticated operations are confined to the containing application.
@MainActor
final class ShareViewController: UIViewController {
    private var load: Task<Void, Never>?
    private var batch: ImportBatch?
    private var host: UIHostingController<ShareView>?

    override func viewDidLoad() {
        super.viewDidLoad()
        switch RoamieGroup.preferences?.string(forKey: "appearance") {
        case "light": overrideUserInterfaceStyle = .light
        case "dark": overrideUserInterfaceStyle = .dark
        default: overrideUserInterfaceStyle = .unspecified
        }
        present(.preparing)
        load = Task { [weak self] in await self?.prepare() }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        load?.cancel()
        batch?.discard()
        batch = nil
    }

    private func prepare() async {
        do {
            let items = extensionContext?.inputItems as? [NSExtensionItem] ?? []
            let providers = items.flatMap { $0.attachments ?? [] }
            let inbox = try ShareInbox.applicationGroup()
            let directory = try inbox.begin()
            do {
                let contents = try await ItemImport.collect(providers, in: directory, photosOnly: false)
                try Task.checkCancellation()
                batch = ImportBatch(contents: contents, directory: directory)
                present(.review(contents))
            } catch {
                try? FileManager.default.removeItem(at: directory)
                throw error
            }
        } catch {
            if !Task.isCancelled { present(.failed) }
        }
    }

    private func save() {
        guard let batch else { return }
        self.batch = nil
        do {
            try ShareInbox.applicationGroup().publish(batch.contents, from: batch.directory)
            present(.saved)
        } catch {
            batch.discard()
            present(.failed)
        }
    }

    private func close() {
        load?.cancel()
        batch?.discard()
        batch = nil
        extensionContext?.completeRequest(returningItems: nil)
    }

    private func present(_ state: ShareState) {
        let content = ShareView(state: state, save: { [weak self] in self?.save() },
                               close: { [weak self] in self?.close() })
        if let host {
            host.rootView = content
            return
        }
        let host = UIHostingController(rootView: content)
        self.host = host
        addChild(host)
        host.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(host.view)
        NSLayoutConstraint.activate([
            host.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            host.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            host.view.topAnchor.constraint(equalTo: view.topAnchor),
            host.view.bottomAnchor.constraint(equalTo: view.bottomAnchor)
        ])
        host.didMove(toParent: self)
    }
}

private enum ShareState {
    case preparing, review(ShareContents), saved, failed
}

private struct ShareView: View {
    let state: ShareState
    let save: () -> Void
    let close: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                switch state {
                case .preparing:
                    ProgressView(SystemText.loading).frame(maxWidth: .infinity)
                case .review(let content):
                    Text(SystemText.shareTitle).font(.title2.bold())
                    if !content.text.isEmpty { Text(content.text).lineLimit(8) }
                    ForEach(content.files, id: \.key) { file in
                        Label(file.name, systemImage: file.photo ? "photo" : "doc")
                            .lineLimit(2).truncationMode(.middle)
                    }
                    Text(SystemText.shareHint).foregroundStyle(.secondary)
                case .saved:
                    Label(SystemText.saved, systemImage: "checkmark.circle").font(.title2.bold())
                    Text(SystemText.nextStep)
                case .failed:
                    Text(SystemText.unavailable).font(.title2.bold())
                    Text(SystemText.importHint)
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(24)
        }.safeAreaInset(edge: .bottom) {
            VStack(spacing: 8) {
                if case .review = state {
                    Button(action: save) {
                        Text(SystemText.saveShare).font(.headline).padding(.horizontal, 16)
                            .frame(maxWidth: .infinity, minHeight: 52)
                            .foregroundStyle(Color(uiColor: .systemBackground))
                            .background(Capsule().fill(Color.primary))
                    }
                }
                Button(action: close) {
                    Text(closeLabel).frame(maxWidth: .infinity, minHeight: 48).contentShape(Rectangle())
                }
            }.buttonStyle(.plain).padding(.horizontal, 20).padding(.vertical, 12).background(.regularMaterial)
        }
    }

    private var closeLabel: String {
        switch state {
        case .preparing, .review: SystemText.cancel
        case .saved, .failed: SystemText.done
        }
    }
}
