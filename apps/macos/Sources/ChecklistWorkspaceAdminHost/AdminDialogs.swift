import AppKit
import Foundation

/// Native confirmation dialog helper shared by Workspace admin desks, keeping consent text and modal teardown out of web views.
@MainActor
package final class AdminConfirmationModal {
    package struct Prompt {
        package let title: String
        package let detail: String
        package var accessory: String?
        package var cancelTitle = "Cancel"
        package var confirmTitle = "Confirm"
        package var cancelKey = "\r"
        package var confirmKey = ""
        package var alertStyle = NSAlert.Style.informational
        package var monospacedAccessory = false
        package var scrollChars = 400
        package var scrollLines = 8

        package init(title: String, detail: String, confirmTitle: String = "Confirm") {
            self.title = title
            self.detail = detail
            self.confirmTitle = confirmTitle
        }
    }

    package private(set) var alert: NSAlert?

    package init() {}

    package func confirm(_ prompt: Prompt, stillAllowed: () -> Bool = { true }) -> Bool {
        let dialog = NSAlert()
        dialog.messageText = prompt.title
        dialog.alertStyle = prompt.alertStyle
        applyBody(prompt, to: dialog)
        let cancel = dialog.addButton(withTitle: prompt.cancelTitle)
        if !prompt.cancelKey.isEmpty { cancel.keyEquivalent = prompt.cancelKey }
        let confirm = dialog.addButton(withTitle: prompt.confirmTitle)
        confirm.keyEquivalent = prompt.confirmKey
        alert = dialog
        defer { if alert === dialog { alert = nil } }
        return dialog.runModal() == .alertSecondButtonReturn && alert === dialog && stillAllowed()
    }

    package func cancel() {
        guard let dialog = alert else { return }
        alert = nil
        dialog.informativeText = ""
        let scroll = dialog.accessoryView as? NSScrollView
        (scroll?.documentView as? NSTextView)?.string = ""
        if NSApp.modalWindow === dialog.window { NSApp.abortModal() }
        dialog.window.orderOut(nil)
    }

    private func applyBody(_ prompt: Prompt, to dialog: NSAlert) {
        if let accessory = prompt.accessory {
            dialog.informativeText = prompt.detail
            dialog.accessoryView = scrollableText(accessory, size: CGSize(width: 380, height: 140),
                                                  monospaced: prompt.monospacedAccessory)
            return
        }
        let exceedsThreshold = prompt.detail.count > prompt.scrollChars
            || prompt.detail.split(separator: "\n").count > prompt.scrollLines
        if exceedsThreshold {
            dialog.accessoryView = scrollableText(prompt.detail, size: CGSize(width: 440, height: 240),
                                                  monospaced: prompt.monospacedAccessory)
        } else {
            dialog.informativeText = prompt.detail
        }
    }

    private func scrollableText(_ text: String, size: CGSize, monospaced: Bool) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        scroll.frame = NSRect(origin: .zero, size: size)
        if let view = scroll.documentView as? NSTextView {
            view.isEditable = false
            view.font = monospaced
                ? .monospacedSystemFont(ofSize: 12, weight: .regular)
                : .systemFont(ofSize: NSFont.systemFontSize)
            view.string = text
        }
        return scroll
    }
}
