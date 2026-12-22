// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import QuickLook
import UIKit

/// Quick Look keeps a weak data source. This controller owns its one local
/// capability until dismissal. No signed link or path enters the UI bridge.
@MainActor
final class DocumentPreview: QLPreviewController, QLPreviewControllerDataSource, QLPreviewControllerDelegate {
    private final class Document: NSObject, QLPreviewItem {
        let previewItemURL: URL?
        let previewItemTitle: String?

        init(url: URL, name: String) {
            previewItemURL = url
            previewItemTitle = ImportedFile.label(name)
        }
    }

    private var item: Document?

    static func show(_ file: URL, name: String, from presenter: UIViewController) throws {
        let document = Document(url: file, name: name)
        guard presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil,
              QLPreviewController.canPreviewItem(document) else {
            try? FileManager.default.removeItem(at: file)
            throw HostFailure.unavailable
        }
        let preview = DocumentPreview()
        preview.item = document
        preview.dataSource = preview
        preview.delegate = preview
        presenter.present(preview, animated: true)
    }

    func numberOfPreviewItems(in controller: QLPreviewController) -> Int { item == nil ? 0 : 1 }

    func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> QLPreviewItem {
        item ?? NSURL()
    }

    nonisolated func previewControllerDidDismiss(_ controller: QLPreviewController) {
        Task { @MainActor in
            if let url = item?.previewItemURL { try? FileManager.default.removeItem(at: url) }
            item = nil
        }
    }
}
