// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import PhotosUI
import UIKit
import UniformTypeIdentifiers

@MainActor
final class MediaPicker: NSObject, UINavigationControllerDelegate, UIImagePickerControllerDelegate,
                         UIDocumentPickerDelegate, PHPickerViewControllerDelegate, UIAdaptivePresentationControllerDelegate {
    private var pending: CheckedContinuation<ImportBatch?, Error>?
    private weak var current: UIViewController?
    private weak var exporting: UIDocumentPickerViewController?

    func pick(source: String, from presenter: UIViewController) async throws -> ImportBatch? {
        let controller: UIViewController
        switch source {
        case "photo":
            var config = PHPickerConfiguration()
            config.filter = .any(of: [.images, .videos])
            config.selectionLimit = ImportedFile.maximumCount
            config.selection = .ordered
            config.preferredAssetRepresentationMode = .current
            let photos = PHPickerViewController(configuration: config)
            photos.delegate = self
            controller = photos
        case "file":
            let documents = UIDocumentPickerViewController(forOpeningContentTypes: [.data], asCopy: true)
            documents.allowsMultipleSelection = true
            documents.delegate = self
            controller = documents
        case "camera":
            guard UIImagePickerController.isSourceTypeAvailable(.camera) else { throw HostFailure.unavailable }
            try await requireCameraAccess()
            let camera = UIImagePickerController()
            camera.sourceType = .camera
            camera.mediaTypes = [UTType.image.identifier]
            camera.delegate = self
            controller = camera
        default: throw HostFailure.unavailable
        }
        return try await present(controller, from: presenter)
    }

    func save(_ original: OriginalFile, from presenter: UIViewController) async throws {
        defer { withExtendedLifetime(original) {} }
        let file = original.file
        guard pending == nil else { throw HostFailure.unavailable }
        let documents = UIDocumentPickerViewController(forExporting: [file], asCopy: true)
        exporting = documents
        defer { exporting = nil }
        documents.delegate = self
        _ = try await present(documents, from: presenter)
    }

    private func present(_ controller: UIViewController, from presenter: UIViewController) async throws -> ImportBatch? {
        guard pending == nil, presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil else {
            throw HostFailure.unavailable
        }
        return try await withCheckedThrowingContinuation { result in
            pending = result
            current = controller
            controller.presentationController?.delegate = self
            presenter.present(controller, animated: true)
        }
    }

    func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
        guard !results.isEmpty else { cancel(picker); return }
        receive(picker) { directory in
            try await ItemImport.collect(results.map(\.itemProvider), in: directory, photosOnly: true)
        }
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        guard controller !== exporting, !urls.isEmpty else { cancel(controller); return }
        receive(controller) { directory in
            try await Self.importDocuments(urls, directory: directory)
        }
    }

    nonisolated private static func importDocuments(_ sources: [URL], directory: URL) async throws -> ShareContents {
        guard sources.count <= ImportedFile.maximumCount else { throw ImportFailure.tooLarge }
        var remaining = ImportedFile.maximumBytes
        var files: [ImportedFile] = []
        for url in sources {
            let access = url.startAccessingSecurityScopedResource()
            defer { if access { url.stopAccessingSecurityScopedResource() } }
            let item = try ImportedFile.copy(url, to: directory, photo: false, remaining: remaining)
            files.append(item)
            remaining -= item.bytes
        }
        return ShareContents(text: "", files: files, created: Date())
    }

    func imagePickerController(_ picker: UIImagePickerController,
                               didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
        let photo = info[.originalImage] as? UIImage
        receive(picker) { directory in
            guard let photo else { throw HostFailure.invalidAttachment }
            return try await Self.storeImage(photo, directory: directory)
        }
    }

    nonisolated private static func storeImage(_ image: UIImage, directory: URL) async throws -> ShareContents {
        guard let data = image.jpegData(compressionQuality: 0.95),
              data.count <= ImportedFile.maximumBytes else { throw ImportFailure.tooLarge }
        let file = ImportedFile(key: UUID(), name: "photo.jpg", mime: "image/jpeg", bytes: data.count, photo: true)
        try data.write(to: file.location(in: directory), options: [.atomic, .completeFileProtection])
        return ShareContents(text: "", files: [file], created: Date())
    }

    func presentationControllerDidDismiss(_ controller: UIPresentationController) { cancel(controller.presentedViewController) }
    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { cancel(controller) }
    func imagePickerControllerDidCancel(_ picker: UIImagePickerController) { cancel(picker) }

    func stop() {
        if let current { cancel(current) }
    }

    private func cancel(_ controller: UIViewController) {
        guard controller === current, let pending else { return }
        self.pending = nil
        current = nil
        if controller.presentingViewController != nil { controller.dismiss(animated: true) }
        pending.resume(returning: nil)
    }

    private func receive(_ controller: UIViewController, load: @escaping @MainActor (URL) async throws -> ShareContents) {
        guard controller === current, let pending else { return }
        self.pending = nil
        current = nil
        if controller.presentingViewController != nil { controller.dismiss(animated: true) }
        Task {
            let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            do {
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                    attributes: [.posixPermissions: 0o700, .protectionKey: FileProtectionType.complete])
                let contents = try await load(directory)
                pending.resume(returning: ImportBatch(contents: contents, directory: directory))
            } catch ImportFailure.tooLarge {
                try? FileManager.default.removeItem(at: directory)
                pending.resume(throwing: ImportFailure.tooLarge)
            } catch {
                try? FileManager.default.removeItem(at: directory)
                pending.resume(throwing: HostFailure.invalidAttachment)
            }
        }
    }
}
