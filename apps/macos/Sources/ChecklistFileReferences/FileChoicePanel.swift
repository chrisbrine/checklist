import AppKit
import Foundation

package struct FileChoiceResult: Equatable, Sendable {
    package let url: URL
    package let mode: FileSelectionMode
    package let kind: LocalReferenceKind

    package init(url: URL, mode: FileSelectionMode, kind: LocalReferenceKind) {
        (self.url, self.mode, self.kind) = (url, mode, kind)
    }
}

/// Decides which Finder selection options are legal for a file question.
/// Folders stay on this Mac only; copy and local reference are mutually exclusive per question.
package struct FileChoicePolicy: Equatable, Sendable {
    package let questionKind: String
    package let existingMode: FileSelectionMode?
    package let allowsLocalReference: Bool

    package init(questionKind: String, existingMode: FileSelectionMode? = nil, allowsLocalReference: Bool = true) {
        self.questionKind = questionKind
        self.existingMode = existingMode
        self.allowsLocalReference = allowsLocalReference
    }

    package var choosesDirectoriesOnly: Bool { questionKind == "directory" }
    package var canChooseDirectories: Bool { choosesDirectoriesOnly || (questionKind == "either" && canKeepOnMac) }
    package var canSendCopy: Bool { !choosesDirectoriesOnly && existingMode != .localReference }
    package var canKeepOnMac: Bool { allowsLocalReference && existingMode != .copy }

    package var defaultMode: FileSelectionMode {
        if choosesDirectoriesOnly { return .localReference }
        return canSendCopy ? .copy : .localReference
    }

    package var restrictionNote: String? {
        if choosesDirectoriesOnly {
            return "Folders stay on this Mac. Only the verified reference is shared."
        }
        if existingMode == .copy {
            return "This question already has an uploaded copy. Remove it first to keep files on this Mac."
        }
        if existingMode == .localReference {
            return "This question already keeps a file on this Mac. Remove it first to send a copy."
        }
        if !allowsLocalReference {
            return "Bind a folder in Project Settings to keep files on this Mac."
        }
        return nil
    }
}

@MainActor
package enum FileChoicePanel {
    package static func choose(policy: FileChoicePolicy, window: NSWindow?) async -> FileChoiceResult? {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = policy.canChooseDirectories
        panel.canChooseFiles = !policy.choosesDirectoriesOnly
        panel.prompt = policy.choosesDirectoriesOnly ? "Keep on this Mac" : "Choose"
        let accessory = ModeAccessory(policy: policy)
        panel.accessoryView = accessory.view
        let response = await runPanel(panel, window: window)
        guard response == .OK, let url = panel.url else { return nil }
        let isDir = policy.choosesDirectoriesOnly || isRealDirectory(url)
        let mode: FileSelectionMode = isDir ? .localReference : accessory.selectedMode
        let kind: LocalReferenceKind = isDir ? .directory : .file
        return FileChoiceResult(url: url, mode: mode, kind: kind)
    }

    private static func isRealDirectory(_ url: URL) -> Bool {
        let values = try? url.resourceValues(forKeys: [.isDirectoryKey, .isPackageKey])
        return values?.isDirectory == true && values?.isPackage != true
    }

    package static func relink(name: String, kind: LocalReferenceKind, window: NSWindow?) async -> URL? {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = (kind == .directory)
        panel.canChooseFiles = (kind == .file)
        let noun = kind == .directory ? "folder" : "file"
        panel.title = "Find the \(noun) again…"
        panel.message = "Choose “\(name)” inside this project’s bound folder on this Mac."
        panel.prompt = "Relink"
        let response = await runPanel(panel, window: window)
        return response == .OK ? panel.url : nil
    }

    private static func runPanel(_ panel: NSOpenPanel, window: NSWindow?) async -> NSApplication.ModalResponse {
        if let window { return await panel.beginSheetModal(for: window) }
        return await panel.begin()
    }
}

@MainActor
private final class ModeAccessory: NSObject {
    let view: NSStackView
    private(set) var selectedMode: FileSelectionMode
    private var copyButton: NSButton?
    private var keepButton: NSButton?

    init(policy: FileChoicePolicy) {
        selectedMode = policy.defaultMode
        view = NSStackView()
        super.init()
        view.orientation = .vertical
        view.alignment = .leading
        view.spacing = 6
        view.edgeInsets = NSEdgeInsets(top: 8, left: 12, bottom: 8, right: 12)
        if !policy.choosesDirectoriesOnly {
            addModeButtons(policy: policy)
        }
        if let note = policy.restrictionNote {
            let label = NSTextField(wrappingLabelWithString: note)
            label.textColor = .secondaryLabelColor
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            view.addArrangedSubview(label)
        }
    }

    private func addModeButtons(policy: FileChoicePolicy) {
        let copy = NSButton(radioButtonWithTitle: "Send a copy", target: self, action: #selector(pickCopy))
        let keep = NSButton(radioButtonWithTitle: "Keep the file on this Mac", target: self, action: #selector(pickKeep))
        copy.isEnabled = policy.canSendCopy
        keep.isEnabled = policy.canKeepOnMac
        copy.state = selectedMode == .copy ? .on : .off
        keep.state = selectedMode == .localReference ? .on : .off
        copyButton = copy
        keepButton = keep
        view.addArrangedSubview(copy)
        view.addArrangedSubview(keep)
    }

    @objc private func pickCopy() {
        selectedMode = .copy
        copyButton?.state = .on
        keepButton?.state = .off
    }

    @objc private func pickKeep() {
        selectedMode = .localReference
        copyButton?.state = .off
        keepButton?.state = .on
    }
}
