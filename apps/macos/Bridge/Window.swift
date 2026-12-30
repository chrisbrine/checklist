import AppKit
import UniformTypeIdentifiers
import Quartz
import WebKit

@_cdecl("checklist_window")
@MainActor public func checklistWindow(_ pointer: UnsafeRawPointer, _ smoke: Int32) {
    let web = Unmanaged<WKWebView>.fromOpaque(pointer).takeUnretainedValue()
    MacWindow.shared.install(web, smoke: smoke != 0)
}

@_cdecl("checklist_window_ready")
@MainActor public func checklistWindowReady() -> Int32 { MacWindow.shared.ready ? 1 : 0 }

@MainActor final class MacWindow: NSObject, WKScriptMessageHandler {
    static let shared = MacWindow()
    private(set) weak var web: WKWebView?
    private var status: NSStatusItem?
    private var shortcut: RegisteredCaptureShortcut?
    private let preview = Preview()
    private var busy = false
    private var smoke = false
    private(set) var ready = false

    func install(_ web: WKWebView, smoke: Bool) {
        self.web = web
        self.smoke = smoke
        ready = false
        web.configuration.userContentController.add(self, name: "checklistMac")
        guard !smoke else { return }
        Menu.install(self)
        NotificationCenter.default.addObserver(preview, selector: #selector(Preview.close(_:)),
                                               name: NSApplication.willTerminateNotification, object: nil)
        if (UserDefaults.standard.object(forKey: "showMenuBarItem") as? Bool) ?? true {
            status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            let button = status?.button
            button?.image = NSImage(systemSymbolName: "checklist", accessibilityDescription: "Quick capture")
            button?.toolTip = "Checklist — Quick capture"
            status?.menu = captureMenu()
        }
        if let key = QuickCaptureShortcut.load() {
            shortcut = RegisteredCaptureShortcut(key) { [weak self] in self?.capture() }
        }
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
        guard let window = web?.window else { return }
        NSApp.activate()
        window.deminiaturize(nil)
        window.makeKeyAndOrderFront(nil)
    }

    @objc private func quit() { NSApp.terminate(nil) }
    @objc func capture() { newTicket(paste: false) }
    @objc func pasteTicket() { newTicket(paste: true) }

    @objc func ownerAction(_ item: NSMenuItem) {
        guard let command = item.representedObject as? String, let web, ready else { return }
        showWindow()
        web.callAsyncJavaScript("return window.checklistMacAction(command)", arguments: ["command": command],
                                in: nil, in: .page, completionHandler: nil)
    }

    private func newTicket(paste: Bool) {
        showWindow()
        guard let web else { return }
        let script = "window.checklistMacCapture([])"
        web.window?.makeFirstResponder(web)
        web.evaluateJavaScript(script) { [weak web] ready, _ in
            guard ready as? Bool == true, paste, let web else { return }
            web.tryToPerform(#selector(NSText.paste(_:)), with: nil)
        }
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.webView === web, message.frameInfo.isMainFrame,
              let url = message.frameInfo.request.url,
              url.absoluteString.split(separator: "#").first == "checklist-app://localhost/index.html"
        else { return }
        if message.body as? String == "ready" { ready = true }
        if smoke, let probe = message.body as? [String: String], let path = probe["probeDownload"], !busy {
            busy = true
            Task { defer { busy = false }; await probeDownload(path) }
        } else if !smoke { handle(message.body) }
    }

    private func handle(_ body: Any) {
        if let count = body as? Int, count >= 0 {
            updateBadge(count)
        } else if let export = body as? [String: Any], let web {
            save(export, web: web)
        } else if let path = body as? String, !busy, path.hasPrefix("/v1/web/projects/"),
                  path.hasSuffix("&download=1"), path.utf8.count <= 4096 {
            busy = true
            Task { defer { busy = false }; await download(path) }
        }
    }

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

    private func download(_ path: String) async {
        guard let web, let digest = Self.digest(path) else { return }
        let choice = NSAlert()
        choice.messageText = "Open this file?"
        choice.addButton(withTitle: "Quick Look")
        choice.addButton(withTitle: "Save As…")
        choice.addButton(withTitle: "Cancel")
        let action = choice.runModal()
        guard action == .alertFirstButtonReturn || action == .alertSecondButtonReturn else { return }
        do {
            let reply = try await fetch(path, from: web)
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
        panel?.close()
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        folder = directory
        let file = directory.appending(path: name)
        do { try data.write(to: file, options: .withoutOverwriting) }
        catch { retire(); throw error }
        let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 820, height: 600),
                            styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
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
            panel?.close()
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
        try present(reply, digest: digest, save: true, fixture: target)
        guard let file = (panel?.contentView as? QLPreviewView)?.previewItem as? URL,
              try Data(contentsOf: file).sha256 == digest, try Data(contentsOf: target) == Data(contentsOf: file)
        else { throw CocoaError(.fileReadCorruptFile) }
    }

    static func view(file: URL, frame: NSRect) -> QLPreviewView {
        let view = QLPreviewView(frame: frame, style: .normal) ?? QLPreviewView()
        view.previewItem = file as NSURL
        return view
    }

    @objc func close(_ notification: Notification) { panel?.close() }

    func windowWillClose(_ notification: Notification) {
        (panel?.contentView as? QLPreviewView)?.previewItem = nil
        panel = nil
        retire()
    }

    private func retire() {
        if let folder { try? FileManager.default.trashItem(at: folder, resultingItemURL: nil) }
        folder = nil
    }
}
