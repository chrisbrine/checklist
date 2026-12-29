import AppKit
import ChecklistCapture
import SwiftUI

@MainActor
package final class QuickCaptureController: NSObject, NSWindowDelegate, NSMenuDelegate {
    package static let menuBarKey = "showMenuBarItem"
    private static let frameKey = "NSWindow Frame ChecklistQuickCapture"
    package let lifecycle = CaptureLifecycle()
    package let input = QuickCaptureInput()
    let preferences: UserDefaults

    private var panel: QuickCapturePanel?
    private var shortcut: RegisteredCaptureShortcut?
    private var statusItem: NSStatusItem?
    private var makeContent: (() -> AnyView)?
    private var openMain: (() -> Void)?
    private var showWhenReady = false
    private var waitingToQuit = false
    private var editors: [CaptureEditor] = []
    package private(set) var shortcutProblem: String?

    package init(preferences: UserDefaults = .standard) {
        self.preferences = preferences
        super.init()
        lifecycle.didProcessInput = { [weak self] id in self?.input.acknowledge(id) }
    }

    package func configure(openMain: @escaping () -> Void, content: @escaping () -> AnyView) {
        self.openMain = openMain
        guard makeContent == nil else { return }
        makeContent = content
        updateMenuBar()
        applyShortcut(QuickCaptureShortcut.load(preferences))
        if showWhenReady { show() }
    }

    package func show(files: [URL] = [], clipboard: CaptureInput? = nil) {
        input.append(files: files)
        if let clipboard { input.append(clipboard) }
        guard let makeContent else { showWhenReady = true; return }
        showWhenReady = false
        if let panel { panel.makeKeyAndOrderFront(nil); return }
        let panel = QuickCapturePanel(lifecycle: lifecycle)
        panel.delegate = self
        panel.contentView = NSHostingView(rootView: makeContent())
        panel.center()
        if let frame = preferences.string(forKey: Self.frameKey) { panel.setFrame(from: frame) }
        self.panel = panel
        panel.makeKeyAndOrderFront(nil)
    }

    package func close() {
        if confirmUnstoredInputs(action: "Close") { hide(clearingInput: true) }
    }

    private func hide(clearingInput: Bool) {
        if let panel { preferences.set(panel.frameDescriptor, forKey: Self.frameKey) }
        panel?.orderOut(nil)
        panel?.contentView = nil
        panel = nil
        if clearingInput { input.clear() }
    }

    package func windowShouldClose(_ sender: NSWindow) -> Bool {
        if let requestClose = lifecycle.requestClose { requestClose() }
        else { hide(clearingInput: false) }
        return false
    }

    package func applyShortcut(_ next: QuickCaptureShortcut?) {
        shortcut?.unregister()
        shortcut = nil
        shortcutProblem = nil
        guard let next else { return }
        shortcut = RegisteredCaptureShortcut(next) { [weak self] in self?.show() }
        if shortcut == nil { shortcutProblem = "Could not register \(next.display). It may be in use." }
    }

    package func updateMenuBar() {
        guard preferences.object(forKey: Self.menuBarKey) as? Bool ?? true else {
            if let statusItem { NSStatusBar.system.removeStatusItem(statusItem) }
            statusItem = nil
            return
        }
        guard statusItem == nil else { return }
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        item.button?.image = NSImage(systemSymbolName: "checklist", accessibilityDescription: "Checklist")
        item.button?.setAccessibilityLabel("Checklist")
        item.menu = makeMenu()
        statusItem = item
    }

    private func makeMenu() -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = self
        menu.addItem(menuItem("New Ticket…", action: #selector(openPanel)))
        menu.addItem(menuItem("New Ticket from Clipboard…", action: #selector(openClipboard)))
        menu.addItem(.separator())
        menu.addItem(menuItem("Open Checklist", action: #selector(openWorkspace)))
        menu.addItem(menuItem("Quit Checklist", action: #selector(quit)))
        return menu
    }

    private func menuItem(_ title: String, action: Selector) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        return item
    }

    package func menuNeedsUpdate(_ menu: NSMenu) {
        let pasteboard = NSPasteboard.general
        let canPaste = pasteboard.canReadObject(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) ||
            pasteboard.canReadObject(forClasses: [NSImage.self], options: nil)
        menu.item(at: 1)?.isEnabled = canPaste
    }

    @objc private func openPanel() { show() }
    @objc private func openClipboard() { show(clipboard: CaptureInput.clipboard()) }
    @objc private func openWorkspace() {
        NSApp.activate()
        openMain?()
    }
    @objc private func quit() { NSApp.terminate(nil) }

    package func addEditor(_ editor: CaptureLifecycle) {
        editors = editors.filter { $0.value != nil && $0.value !== editor }
        editors.append(CaptureEditor(editor))
    }

    package func prepareToQuit(_ app: NSApplication) -> NSApplication.TerminateReply {
        let pending = ([lifecycle] + editors.compactMap(\.value)).compactMap(\.saveForQuit)
        guard !pending.isEmpty else { return confirmUnstoredInputs(action: "Quit") ? .terminateNow : .terminateCancel }
        guard !waitingToQuit else { return .terminateLater }
        waitingToQuit = true
        Task {
            let saved = await storeAll(pending)
            waitingToQuit = false
            app.reply(toApplicationShouldTerminate: saved && confirmUnstoredInputs(action: "Quit"))
            if !saved { showUnfinishedCapture() }
        }
        return .terminateLater
    }

    private func confirmUnstoredInputs(action: String) -> Bool {
        guard !input.deliveries.isEmpty else { return true }
        let alert = NSAlert()
        alert.messageText = "Files are waiting for capture"
        alert.informativeText = "Resolve the queued files in Quick Capture to keep them in the draft."
        alert.addButton(withTitle: "Keep Open")
        alert.addButton(withTitle: "\(action) Without Queued Files")
        return alert.runModal() == .alertSecondButtonReturn
    }

    private func storeAll(_ saves: [() async -> Bool]) async -> Bool {
        for save in saves {
            guard await save() else { return false }
        }
        return true
    }

    private func showUnfinishedCapture() {
        let alert = NSAlert()
        alert.messageText = "Capture needs attention"
        alert.informativeText = "Wait for the draft or file operation to finish, or resolve the error in the capture form before quitting."
        _ = alert.runModal()
    }
}

private final class CaptureEditor {
    weak var value: CaptureLifecycle?
    init(_ lifecycle: CaptureLifecycle) { value = lifecycle }
}
