import AppKit
import UniformTypeIdentifiers

@MainActor
final class IntakeDialogs {
    var review: ((String, String) -> Bool)?
    var picker: (() -> [URL]?)?
    private weak var presented: NSWindow?

    func choose() -> [URL]? {
        if let picker { return picker() }
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        panel.allowedContentTypes = [.data]
        panel.canChooseDirectories = false
        presented = panel
        defer { presented = nil }
        return panel.runModal() == .OK ? panel.urls : nil
    }

    func confirm(_ title: String, detail: String) -> Bool {
        if let review { return review(title, detail) }
        let alert = NSAlert()
        alert.messageText = title
        alert.alertStyle = .informational
        if detail.count > 400 || detail.split(separator: "\n").count > 8 {
            let scroll = NSTextView.scrollableTextView()
            scroll.frame = NSRect(x: 0, y: 0, width: 440, height: 230)
            guard let text = scroll.documentView as? NSTextView else { return false }
            text.isEditable = false
            text.string = detail
            alert.accessoryView = scroll
        } else { alert.informativeText = detail }
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: title)
        presented = alert.window
        defer { presented = nil }
        return alert.runModal() == .alertSecondButtonReturn
    }

    func dismiss() {
        guard let presented, NSApp.modalWindow === presented else { return }
        NSApp.abortModal()
        presented.orderOut(nil)
    }
}
