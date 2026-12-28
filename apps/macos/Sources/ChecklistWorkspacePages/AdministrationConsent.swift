import AppKit
import ChecklistWorkspaceAdminHost

@MainActor
final class AdministrationConsent: AdminConsent {
    private var alert: NSAlert?

    func cancel() {
        if let alert, NSApp.modalWindow == alert.window { NSApp.abortModal() }
    }

    func ask(_ name: String, title: String, target: String) -> Bool {
        let prompt = NSAlert()
        alert = prompt
        defer { alert = nil }
        prompt.messageText = title
        let action = name.replacingOccurrences(of: "_", with: " ").capitalized
        prompt.informativeText = "Continue with “\(action)” for \(target)?"
        prompt.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        prompt.addButton(withTitle: "Continue").keyEquivalent = ""
        return prompt.runModal() == .alertSecondButtonReturn
    }
}
