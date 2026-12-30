import AppKit
import UniformTypeIdentifiers
import Quartz
import WebKit

@_cdecl("checklist_window")
@MainActor public func checklistWindow(_ pointer: UnsafeRawPointer, _ smoke: Int32, _ capture: Int32) {
    let web = Unmanaged<WKWebView>.fromOpaque(pointer).takeUnretainedValue()
    MacWindow.shared.install(web, smoke: smoke != 0, capture: capture != 0)
}

@_cdecl("checklist_window_ready")
@MainActor public func checklistWindowReady() -> Int32 { MacWindow.shared.ready ? 1 : 0 }

@MainActor final class MacWindow: NSObject, WKScriptMessageHandler {
    static let shared = MacWindow()
    var send: DesktopAction?
    private let views = NSHashTable<WKWebView>.weakObjects()
    private let loaded = NSHashTable<WKWebView>.weakObjects()
    weak var floating: WKWebView?
    private weak var recent: WKWebView?
    var web: WKWebView? {
        let pages = views.allObjects.filter { $0 !== floating }
        return pages.first { $0.window?.isKeyWindow == true } ?? recent ?? pages.first
    }
    private var installed = false
    private var registered: QuickCaptureShortcut?
    private var status: NSStatusItem?
    private var shortcut: RegisteredCaptureShortcut?
    private let preview = Preview()
    private var busy = false
    private var smoke = false
    var ready: Bool { web.map(loaded.contains) ?? false }

    func install(_ page: WKWebView, smoke: Bool, capture: Bool) {
        views.add(page)
        if capture { floating = page } else { recent = page }
        self.smoke = smoke
        page.configuration.userContentController.add(self, name: "checklistMac")
        guard !smoke, !installed else { return }
        installed = true
        Menu.install(self)
        DesktopLifecycle.shared.observe()
        BuildIdentity.inspect()
        NotificationCenter.default.addObserver(preview, selector: #selector(Preview.close(_:)),
                                               name: NSApplication.willTerminateNotification, object: nil)
    }

    func configure(_ key: QuickCaptureShortcut?, visible: Bool) -> Bool {
        if !visible, let status {
            NSStatusBar.system.removeStatusItem(status)
            self.status = nil
        } else if visible && status == nil {
            status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            status?.button?.image = NSImage(systemSymbolName: "checklist", accessibilityDescription: "Quick capture")
            status?.button?.toolTip = "Checklist — Quick capture"
            status?.menu = captureMenu()
        }
        guard key != registered else { return true }
        shortcut?.unregister()
        registered = nil
        shortcut = nil
        if let key {
            shortcut = RegisteredCaptureShortcut(key) { [weak self] in self?.capture() }
            guard shortcut != nil else { return false }
            registered = key
        }
        return true
    }

    func captureMenu() -> NSMenu {
        let menu = NSMenu()
        for (title, action) in [("New Ticket…", #selector(capture)),
                                ("New Ticket from Clipboard…", #selector(pasteTicket)),
                                ("Open Checklist", #selector(showWindow)),
                                ("Quit Checklist", #selector(quit))] {
            menu.addItem(withTitle: title, action: action, keyEquivalent: "").target = self
        }
        return menu
    }

    @objc func showWindow() {
        guard let window = web?.window else { send?(4, nil, 0); return }
        NSApp.activate()
        window.deminiaturize(nil)
        window.makeKeyAndOrderFront(nil)
    }

    @objc func newWindow() { send?(1, nil, 0) }
    @objc func reopen() { send?(2, nil, 0) }
    @objc func quit() { send?(5, nil, 0) }
    @objc func capture() { newTicket(paste: false) }
    @objc func pasteTicket() { newTicket(paste: true) }

    @objc func ownerAction(_ item: NSMenuItem) {
        guard let command = item.representedObject as? String, let web, ready else { return }
        showWindow()
        web.callAsyncJavaScript("return window.checklistMacAction(command)", arguments: ["command": command],
                                in: nil, in: .page, completionHandler: nil)
    }

    private func newTicket(paste: Bool) {
        NSApp.activate()
        send?(paste ? 8 : 3, nil, 0)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let page = message.webView, views.contains(page), message.frameInfo.isMainFrame,
              let url = message.frameInfo.request.url,
              url.absoluteString.split(separator: "#").first == "checklist-app://localhost/index.html"
        else { return }
        if message.body as? String == "ready" { loaded.add(page) }
        if smoke, let probe = message.body as? [String: String], let path = probe["probeDownload"], !busy {
            busy = true
            Task { defer { busy = false }; await probeDownload(path) }
        } else if !smoke { handle(message.body, web: page) }
    }

    private func handle(_ body: Any, web: WKWebView) {
        if let count = body as? Int, count >= 0 {
            updateBadge(count)
        } else if let export = body as? [String: Any] {
            save(export, web: web)
        } else if let path = body as? String, !busy, path.hasPrefix("/v1/web/projects/"),
                  path.hasSuffix("&download=1"), path.utf8.count <= 4096 {
            busy = true
            Task { defer { busy = false }; await download(path, web: web) }
        }
    }

    func dismissPreview() { preview.dismiss() }

    func updateBadge(_ count: Int) {
        let enabled = UserDefaults.standard.object(forKey: "showDockBadge") as? Bool ?? true
        NSApp.dockTile.badgeLabel = enabled && count > 0 ? (count > 99 ? "99+" : String(count)) : nil
    }

    private func save(_ export: [String: Any], web: WKWebView) {
        guard !busy else { web.evaluateJavaScript("window.checklistMacFinish()"); return }
        busy = true
        Task {
            defer { busy = false; web.evaluateJavaScript("window.checklistMacFinish()") }
            do { try await Export.save(export, from: web) }
            catch {
                let warning = NSAlert()
                warning.messageText = "Couldn’t save the export. Try exporting again."
                warning.runModal()
            }
        }
    }

    private func download(_ path: String, web: WKWebView) async {
        guard let digest = Self.digest(path) else { return }
        let choice = NSAlert()
        choice.messageText = "Open this file?"
        choice.addButton(withTitle: "Quick Look")
        choice.addButton(withTitle: "Save As…")
        choice.addButton(withTitle: "Cancel")
        let action = choice.runModal()
        guard action == .alertFirstButtonReturn || action == .alertSecondButtonReturn else { return }
        do {
            let reply = try await fetch(path, from: web)
            guard checklistSessionLocked() == 0 else { return }
            try preview.present(reply, digest: digest, save: action == .alertSecondButtonReturn)
        } catch {
            let warning = NSAlert()
            warning.messageText = "Couldn’t verify or open the file. Try downloading it again."
            warning.runModal()
        }
    }
    static func digest(_ path: String) -> String? {
        guard path.hasPrefix("/v1/web/projects/"), path.utf8.count <= 4096,
              let url = URLComponents(string: path), url.fragment == nil,
              let query = url.queryItems, query.map(\.name) == ["object_version", "sha256", "download"]
        else { return nil }
        return exactDigest(query, url: url)
    }

    private static func exactDigest(_ query: [URLQueryItem], url: URLComponents) -> String? {
        guard let text = query[0].value, let version = Int64(text), version > 0, String(version) == text,
              let digest = query[1].value, digest.utf8.count == 64,
              digest.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
              url.percentEncodedQuery == "object_version=\(version)&sha256=\(digest)&download=1"
        else { return nil }
        return digest
    }

    private func fetch(_ path: String, from web: WKWebView) async throws -> [String: Any] {
        let value = try await web.callAsyncJavaScript(
            "return await window.checklistMacDownload(path)",
            arguments: ["path": path], in: nil, contentWorld: .page
        )
        guard let reply = value as? [String: Any] else { throw ClientError.credentialMismatch }
        return reply
    }

    // Only the isolated smoke process can choose a noninteractive destination.
    // Exercise the production transfer, verification and both native file sinks.
    private func probeDownload(_ path: String) async {
        guard let web, let digest = Self.digest(path), path.contains("/tickets/ticket-one/attachments/"),
              digest == Data("Checklist desktop attachment".utf8).sha256 else { return }
        do {
            let reply = try await fetch(path, from: web)
            try preview.probe(reply, digest: digest)
            print("Verified fixture download in Quick Look and Save As. Digest mismatch refused by both.")
            _ = try? await web.evaluateJavaScript("window.checklistMacDownloadVerified = true")
        } catch {
            print("Native download probe failed")
            _ = try? await web.evaluateJavaScript("window.checklistMacDownloadVerified = false")
        }
    }

}

@MainActor final class Preview: NSObject, NSWindowDelegate {
    private var panel: NSPanel?
    private var folder: URL?
    private(set) var releases = 0

    func present(_ reply: [String: Any], digest: String, save: Bool, fixture: URL? = nil) throws {
        guard reply["status"] as? Int == 200, let encoded = reply["bytes_base64"] as? String,
              let data = Data(base64Encoded: encoded), data.sha256 == digest
        else { throw ClientError.credentialMismatch }
        let mime = reply["type"] as? String
        let ext = mime.flatMap { UTType(mimeType: $0)?.preferredFilenameExtension } ?? "bin"
        let name = "Checklist.\(ext)"
        if save {
            if let url = fixture ?? Self.destination(name) { try data.write(to: url, options: .atomic) }
            return
        }
        dismiss()
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        folder = directory
        let file = directory.appending(path: name)
        do { try data.write(to: file, options: .withoutOverwriting) }
        catch { retire(); throw error }
        let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 820, height: 600),
                            styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        panel.isReleasedWhenClosed = false
        panel.contentView = Self.view(file: file, frame: panel.contentView?.bounds ?? .zero)
        panel.delegate = self
        panel.title = "Quick Look"
        self.panel = panel
        if fixture == nil {
            panel.center()
            panel.makeKeyAndOrderFront(nil)
        }
    }

    private static func destination(_ name: String) -> URL? {
        let picker = NSSavePanel()
        picker.nameFieldStringValue = name
        return picker.runModal() == .OK ? picker.url : nil
    }

    func probe(_ reply: [String: Any], digest: String) throws {
        let target = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer {
            dismiss()
            if FileManager.default.fileExists(atPath: target.path) {
                try? FileManager.default.trashItem(at: target, resultingItemURL: nil)
            }
        }
        for save in [false, true] {
            do {
                try present(reply, digest: String(repeating: "0", count: 64), save: save, fixture: target)
                throw CocoaError(.fileReadCorruptFile)
            } catch ClientError.credentialMismatch {}
            guard panel == nil, !FileManager.default.fileExists(atPath: target.path) else {
                throw CocoaError(.fileReadCorruptFile)
            }
        }
        try present(reply, digest: digest, save: false, fixture: target)
        guard let first = panel else { throw CocoaError(.fileReadCorruptFile) }
        let count = releases
        try present(reply, digest: digest, save: false, fixture: target)
        windowWillClose(Notification(name: NSWindow.willCloseNotification, object: first))
        guard releases == count + 1 else { throw CocoaError(.fileReadCorruptFile) }
        try present(reply, digest: digest, save: true, fixture: target)
        guard let file = (panel?.contentView as? QLPreviewView)?.previewItem as? URL,
              try Data(contentsOf: file).sha256 == digest, try Data(contentsOf: target) == Data(contentsOf: file)
        else { throw CocoaError(.fileReadCorruptFile) }
        try verifyDismissal(file, count: count + 2)
    }

    private func verifyDismissal(_ file: URL, count: Int) throws {
        guard let active = panel else { throw CocoaError(.fileReadCorruptFile) }
        active.close()
        guard releases == count, panel == nil else { throw CocoaError(.fileReadCorruptFile) }
        windowWillClose(Notification(name: NSWindow.willCloseNotification, object: active))
        dismiss()
        guard panel == nil, folder == nil, releases == count,
              (active.contentView as? QLPreviewView)?.previewItem == nil,
              !FileManager.default.fileExists(atPath: file.path) else { throw CocoaError(.fileReadCorruptFile) }
    }

    static func view(file: URL, frame: NSRect) -> QLPreviewView {
        let view = QLPreviewView(frame: frame, style: .normal) ?? QLPreviewView()
        view.previewItem = file as NSURL
        return view
    }

    @objc func close(_ notification: Notification) { dismiss() }

    func dismiss() {
        guard let current = panel else { return }
        finish(current)
        current.close()
    }

    func windowWillClose(_ notification: Notification) {
        guard let closing = notification.object as? NSPanel else { return }
        finish(closing)
    }

    private func finish(_ closing: NSPanel) {
        guard closing === panel else { return }
        panel = nil
        closing.delegate = nil
        (closing.contentView as? QLPreviewView)?.previewItem = nil
        retire()
    }

    private func retire() {
        guard let folder else { return }
        self.folder = nil
        releases += 1
        do { try FileManager.default.trashItem(at: folder, resultingItemURL: nil) }
        catch { NSLog("Checklist could not retire a Quick Look temporary file.") }
    }
}
