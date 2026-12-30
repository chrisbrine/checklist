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
        if !smoke { handle(message.body) }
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
        guard let web, let url = URLComponents(string: path),
              let digest = url.queryItems?.first(where: { $0.name == "sha256" })?.value else { return }
        let choice = NSAlert()
        choice.messageText = "Open this file?"
        choice.addButton(withTitle: "Quick Look")
        choice.addButton(withTitle: "Save As…")
        choice.addButton(withTitle: "Cancel")
        let action = choice.runModal()
        guard action == .alertFirstButtonReturn || action == .alertSecondButtonReturn else { return }
        do {
            let result = try await web.callAsyncJavaScript(
                "return await window.checklistDesktop.request('read', {path, validator:''})",
                arguments: ["path": path], in: nil, contentWorld: .page
            )
            guard let reply = result as? [String: Any], reply["status"] as? Int == 200,
                  let encoded = reply["bytes_base64"] as? String, let data = Data(base64Encoded: encoded),
                  data.sha256 == digest else { throw ClientError.credentialMismatch }
            try preview.present(data, mime: reply["type"] as? String, save: action == .alertSecondButtonReturn)
        } catch {
            let warning = NSAlert()
            warning.messageText = "Couldn’t verify or open the file. Try downloading it again."
            warning.runModal()
        }
    }
}

@MainActor final class Preview: NSObject, NSWindowDelegate {
    private var panel: NSPanel?
    private var folder: URL?

    func present(_ data: Data, mime: String?, save: Bool) throws {
        let ext = mime.flatMap { UTType(mimeType: $0)?.preferredFilenameExtension } ?? "bin"
        let name = "Checklist.\(ext)"
        if save {
            let picker = NSSavePanel()
            picker.nameFieldStringValue = name
            if picker.runModal() == .OK, let url = picker.url { try data.write(to: url, options: .atomic) }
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
        panel.center()
        panel.makeKeyAndOrderFront(nil)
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
