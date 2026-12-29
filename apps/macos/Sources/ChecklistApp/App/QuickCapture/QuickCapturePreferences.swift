import AppKit
import Carbon.HIToolbox
import ChecklistStyle
import SwiftUI

package struct QuickCapturePreferences: View {
    let controller: QuickCaptureController
    @AppStorage private var showMenuBar: Bool
    @StateObject private var shortcutState: RetainedState<QuickCaptureShortcut?>
    @State private var monitor: Any?
    @State private var issue: String?

    private var shortcut: QuickCaptureShortcut? { shortcutState.value }

    package init(controller: QuickCaptureController) {
        self.controller = controller
        _showMenuBar = AppStorage(wrappedValue: true, QuickCaptureController.menuBarKey, store: controller.preferences)
        _shortcutState = StateObject(wrappedValue: RetainedState(QuickCaptureShortcut.load(controller.preferences)))
    }

    package var body: some View {
        Section("Quick Capture") {
            Toggle("Show Checklist in the menu bar", isOn: $showMenuBar)
                .onChange(of: showMenuBar) { controller.updateMenuBar() }
            LabeledContent("Global shortcut") { shortcutControls }
            if let issue { Text(issue).foregroundStyle(.orange).checklistFont(.caption) }
        }
        .onAppear { issue = controller.shortcutProblem }
        .onDisappear(perform: stopRecording)
    }

    private var shortcutControls: some View {
        HStack {
            Text(monitor != nil ? "Press the new shortcut" : shortcut?.display ?? "Off")
            if monitor != nil {
                Button("Cancel", action: stopRecording)
            } else {
                preferenceButtons
            }
        }
    }

    @ViewBuilder private var preferenceButtons: some View {
        Button("Change…", action: startRecording)
        if shortcut != nil { Button("Turn off") { apply(nil) } }
        if shortcut != .standard { Button("Restore Default") { apply(.standard) } }
    }

    private func startRecording() {
        guard monitor == nil else { return }
        issue = nil
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            let keyCode = event.keyCode
            let next = QuickCaptureShortcut.record(keyCode: keyCode, flags: event.modifierFlags,
                                                   characters: event.charactersIgnoringModifiers)
            MainActor.assumeIsolated { handle(keyCode, shortcut: next) }
            return nil
        }
    }

    private func handle(_ keyCode: UInt16, shortcut: QuickCaptureShortcut?) {
        if keyCode == UInt16(kVK_Escape) { stopRecording(); return }
        guard let shortcut else {
            issue = "Use Command, Control or Option with a key."
            return
        }
        apply(shortcut)
        stopRecording()
    }

    private func stopRecording() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
    }

    private func apply(_ next: QuickCaptureShortcut?) {
        QuickCaptureShortcut.save(next, in: controller.preferences)
        controller.applyShortcut(next)
        shortcutState.value = next
        issue = controller.shortcutProblem
    }
}
