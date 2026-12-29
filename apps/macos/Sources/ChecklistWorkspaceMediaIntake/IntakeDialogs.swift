import AppKit
import ChecklistWorkspaceAdminHost
import UniformTypeIdentifiers

@MainActor
final class IntakeDialogs {
    var review: ((String, String) -> Bool)?
    var picker: (() -> [URL]?)?
    private weak var panel: NSOpenPanel?
    private let modal = AdminConfirmationModal()

    func choose() -> [URL]? {
        if let picker { return picker() }
        let openPanel = NSOpenPanel()
        openPanel.allowsMultipleSelection = true
        openPanel.allowedContentTypes = [.data]
        openPanel.canChooseDirectories = false
        panel = openPanel
        defer { panel = nil }
        return openPanel.runModal() == .OK ? openPanel.urls : nil
    }

    func confirm(_ title: String, detail: String) -> Bool {
        if let review { return review(title, detail) }
        var prompt = AdminConfirmationModal.Prompt(title: title, detail: detail, confirmTitle: title)
        prompt.cancelKey = ""
        return modal.confirm(prompt)
    }

    func dismiss() {
        modal.cancel()
        guard let panel, NSApp.modalWindow === panel else { return }
        NSApp.abortModal()
        panel.orderOut(nil)
    }
}
