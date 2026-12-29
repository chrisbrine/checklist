import AppKit
import ChecklistProjectSettings
import ChecklistWorkspaceAdminHost
import Foundation
import UniformTypeIdentifiers

/// All consent, local URLs and clipboard interaction stay in the native process.
@MainActor
class ProjectPrompts {
    private var panel: NSOpenPanel?
    private let modal = AdminConfirmationModal()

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
        var prompt = AdminConfirmationModal.Prompt(
            title: project,
            detail: summary,
            confirmTitle: title.replacingOccurrences(of: "…", with: "")
        )
        prompt.scrollLines = Int.max
        return modal.confirm(prompt)
    }

    func cancel() {
        panel?.cancel(nil)
        modal.cancel()
    }
}
