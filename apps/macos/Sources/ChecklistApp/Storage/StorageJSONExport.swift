import AppKit
import ChecklistOwner
import UniformTypeIdentifiers

@MainActor
func saveStorageJSON(_ value: WatchValue, suggestion: String) {
    let panel = NSSavePanel()
    panel.allowedContentTypes = [.json]
    panel.nameFieldStringValue = suggestion
    guard panel.runModal() == .OK, let destination = panel.url else { return }
    do {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(value).write(to: destination, options: .atomic)
    } catch {
        let alert = NSAlert()
        alert.messageText = "Could not save the export."
        alert.runModal()
    }
}
