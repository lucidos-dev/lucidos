import UIKit
import WebKit

/// Saves the server's own files to a temporary folder, then offers iOS's share
/// sheet. That sheet saves to Files or Photos, or hands the file to an app.
@MainActor
final class Downloads: NSObject {
    private let folder = FileManager.default.temporaryDirectory.appendingPathComponent("downloads", isDirectory: true)
    private var running: [WKDownload] = []
    private var files: [ObjectIdentifier: URL] = [:]
    private let share: (URL) -> Void
    private let failed: () -> Void

    init(share: @escaping (URL) -> Void, failed: @escaping () -> Void) {
        self.share = share
        self.failed = failed
        super.init()
        deleteFiles()
    }

    func start(_ download: WKDownload) {
        running.append(download)
        download.delegate = self
    }

    func cancelAll() {
        for download in running {
            download.delegate = nil
            download.cancel(nil)
        }
        running = []
        files = [:]
        deleteFiles()
    }

    /// Deletes a file the user has saved or turned down.
    func delete(_ file: URL) {
        try? FileManager.default.removeItem(at: file.deletingLastPathComponent())
    }

    private func deleteFiles() {
        try? FileManager.default.removeItem(at: folder)
    }

    /// The file of a download that ran until now.
    private func finish(_ download: WKDownload) -> URL? {
        running.removeAll { $0 === download }
        return files.removeValue(forKey: ObjectIdentifier(download))
    }
}

extension Downloads: WKDownloadDelegate {
    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping @MainActor @Sendable (URL?) -> Void
    ) {
        // WebKit refuses a name that exists, so each download gets its own folder.
        let place = folder.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let file = place.appendingPathComponent((suggestedFilename as NSString).lastPathComponent)
        do {
            try FileManager.default.createDirectory(at: place, withIntermediateDirectories: true)
            files[ObjectIdentifier(download)] = file
            completionHandler(file)
        } catch {
            completionHandler(nil)
        }
    }

    func downloadDidFinish(_ download: WKDownload) {
        if let file = finish(download) { share(file) }
    }

    func download(_ download: WKDownload, didFailWithError error: any Error, resumeData: Data?) {
        _ = finish(download)
        failed()
    }
}
