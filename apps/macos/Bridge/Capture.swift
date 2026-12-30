import AppKit
import Darwin
import WebKit

// The desktop event loop receives file URLs from Finder and the Dock. Never
// pass a local path to the page. Only the shared capture form can stage bytes.
@_cdecl("checklist_open_files")
@MainActor public func checklistOpenFiles(_ data: UnsafePointer<UInt8>, _ count: Int) {
    guard let paths = try? JSONDecoder().decode([String].self, from: Data(bytes: data, count: count)),
          !paths.isEmpty else { return }
    let window = MacWindow.shared
    window.showWindow()
    Task {
        do {
            let files = try await Task.detached { try CaptureFiles.read(paths) }.value
            try await CaptureFiles.deliver(files, to: window)
        } catch {
            let warning = NSAlert()
            warning.messageText = "Couldn’t add these files to Quick Capture."
            warning.informativeText = "Open a new ticket and choose the files again. Each file must be 2 MB or smaller."
            warning.runModal()
        }
    }
}

enum CaptureFiles {
    static func read(_ paths: [String]) throws -> [[String: String]] {
        var total = 0
        return try paths.map { path in
            let fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
            guard fd >= 0 else { throw ClientError.fileStore(errno) }
            defer { close(fd) }
            var info = stat()
            let limit = 2 * 1024 * 1024
            guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
                  info.st_size >= 0, info.st_size <= limit else { throw ClientError.fileStore(EINVAL) }
            let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
            let bytes = try handle.read(upToCount: limit + 1) ?? Data()
            total += bytes.count
            guard bytes.count == info.st_size, total <= 32 * 1024 * 1024 else { throw ClientError.fileStore(EFBIG) }
            return ["name": URL(filePath: path).lastPathComponent, "bytes": bytes.base64EncodedString()]
        }
    }

    @MainActor static func deliver(_ files: [[String: String]], to window: MacWindow) async throws {
        let web = try await captureView(window)
        let added = try await web.callAsyncJavaScript("return window.checklistMacCapture(files)",
            arguments: ["files": files], in: nil, contentWorld: .page)
        guard added as? Bool == true else { throw ClientError.fileStore(EBUSY) }
    }

    @MainActor private static func captureView(_ window: MacWindow) async throws -> WKWebView {
        for _ in 0..<100 {
            if window.ready, let web = window.web,
               let url = web.url, url.absoluteString.split(separator: "#").first == "checklist-app://localhost/index.html" {
                let available = try await web.evaluateJavaScript(
                    "!!document.querySelector('.owner-controls:not([hidden])')"
                )
                if available as? Bool == true { return web }
            }
            try await Task.sleep(for: .milliseconds(100))
        }
        throw ClientError.fileStore(ETIMEDOUT)
    }
}
