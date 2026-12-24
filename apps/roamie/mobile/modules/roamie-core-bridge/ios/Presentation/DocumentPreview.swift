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
        let original: OriginalFile
        var previewItemURL: URL? { original.file }
        var previewItemTitle: String? { original.file.lastPathComponent }

        init(_ original: OriginalFile) { self.original = original }
    }

    private var item: Document?

    static func showIfSupported(_ file: OriginalFile, from presenter: UIViewController) throws -> Bool {
        let document = Document(file)
        guard QLPreviewController.canPreviewItem(document) else { return false }
        guard presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil else {
            throw HostFailure.unavailable
        }
        let preview = DocumentPreview()
        preview.item = document
        preview.dataSource = preview
        preview.delegate = preview
        presenter.present(preview, animated: true)
        return true
    }

    func numberOfPreviewItems(in controller: QLPreviewController) -> Int { item == nil ? 0 : 1 }

    func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> QLPreviewItem {
        item ?? NSURL()
    }

    nonisolated func previewControllerDidDismiss(_ controller: QLPreviewController) {
        Task { @MainActor in item = nil }
    }
}
