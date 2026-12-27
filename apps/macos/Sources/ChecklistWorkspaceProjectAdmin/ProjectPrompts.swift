import AppKit
import ChecklistProjectSettings
import Foundation
import UniformTypeIdentifiers

/// All consent, local URLs and clipboard interaction stay in the native process.
@MainActor
class ProjectPrompts {
    private var panel: NSOpenPanel?
    private var alert: NSAlert?

    func choose(folder: Bool) -> URL? {
        let picker = NSOpenPanel()
        panel = picker
        defer { panel = nil }
        picker.canChooseDirectories = folder
        picker.canChooseFiles = !folder
        picker.allowsMultipleSelection = false
        if !folder { picker.allowedContentTypes = [.png, .jpeg, .webP] }
        return picker.runModal() == .OK ? picker.url : nil
    }

    func confirm(_ title: String, project: String, summary: String) -> Bool {
        let prompt = NSAlert()
        alert = prompt
        defer { alert = nil }
        prompt.messageText = project
        if summary.count > 400 { prompt.accessoryView = details(summary) }
        else { prompt.informativeText = summary }
        prompt.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        prompt.addButton(withTitle: title.replacingOccurrences(of: "…", with: "")).keyEquivalent = ""
        return prompt.runModal() == .alertSecondButtonReturn
    }

    private func details(_ text: String) -> NSView {
        let scroll = NSScrollView(frame: .init(x: 0, y: 0, width: 440, height: 280))
        let view = NSTextView(frame: scroll.bounds)
        view.isEditable = false
        view.isVerticallyResizable = true
        view.textContainer?.widthTracksTextView = true
        view.font = .systemFont(ofSize: NSFont.systemFontSize)
        view.string = text
        scroll.hasVerticalScroller = true
        scroll.documentView = view
        return scroll
    }

    func cancel() {
        panel?.cancel(nil)
        if let alert, NSApp.modalWindow == alert.window { NSApp.abortModal() }
    }
}
