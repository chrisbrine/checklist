import AppKit
import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import UniformTypeIdentifiers

enum StorageExport {
    case project(WatchValue)
    case portable(PortableBackupExport)
}

/// Keep native confirmation text and file destinations completely outside the snapshot.
@MainActor
struct StorageDialogs {
    var confirm: (StorageChange) -> Bool = { change in
        let alert = NSAlert()
        alert.messageText = change.title
        alert.informativeText = change.detail
        if let review = change.review {
            let box = NSScrollView(frame: NSRect(x: 0, y: 0, width: 380, height: 140))
            let list = NSTextView(frame: box.bounds)
            list.isEditable = false
            list.string = review
            list.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
            box.hasVerticalScroller = true
            box.documentView = list
            alert.accessoryView = box
        }
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        alert.addButton(withTitle: "Confirm")
        return alert.runModal() == .alertSecondButtonReturn
    }

    var destination: (StorageExport) -> URL? = { export in
        switch export {
        case .portable:
            let panel = NSOpenPanel()
            panel.canChooseDirectories = true
            panel.canChooseFiles = false
            panel.canCreateDirectories = true
            panel.prompt = "Save Export Here"
            return panel.runModal() == .OK ? panel.url : nil
        case .project:
            let panel = NSSavePanel()
            panel.allowedContentTypes = [.json]
            panel.nameFieldStringValue = "Checklist-project.json"
            return panel.runModal() == .OK ? panel.url : nil
        }
    }
}

extension StorageVisit {
    func saveExport() async throws -> AdminSnapshot {
        guard let export, let project else { throw ClientError.stale }
        try await validate(project.id)
        guard let url = dialogs.destination(export) else { return try page.snapshot(.cancelled, "Export cancelled.") }
        try await validate(project.id)
        do {
            switch export {
            case .project(let value):
                let encoder = JSONEncoder()
                encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
                try encoder.encode(value).write(to: url, options: .atomic)
            case .portable(let portable):
                try await portable.save(using: storage, to: url) { [self] in try await validate(project.id) }
            }
        } catch {
            try await validate(project.id)
            return try page.snapshot(.refused, "Could not verify or save the export. Choose a destination and try again.")
        }
        try await validate(project.id)
        self.export = nil
        receipt?.actions = []
        page.display.groups[0].actions.removeAll { $0 == "save_export" }
        return try page.snapshot(.recorded, "Export saved.")
    }
}
