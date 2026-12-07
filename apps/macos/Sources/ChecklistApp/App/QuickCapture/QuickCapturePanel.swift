import AppKit
import Carbon.HIToolbox
import ChecklistCapture
import Observation
import SwiftUI

@MainActor @Observable
package final class QuickCaptureInput {
    package private(set) var deliveries: [CaptureInput] = []
    package var files: [URL] { deliveries.flatMap(\.files) }

    package init() {}

    package func append(files: [URL]) {
        var known = Set(self.files)
        let fresh = files.filter { $0.isFileURL && known.insert($0).inserted }
        if !fresh.isEmpty { deliveries.append(CaptureInput(files: fresh)) }
    }

    func append(_ delivery: CaptureInput) { deliveries.append(delivery) }

    func acknowledge(_ id: UUID) { deliveries.removeAll { $0.id == id } }

    func clear() { deliveries = [] }
}

@MainActor
final class QuickCapturePanel: NSPanel {
    let lifecycle: CaptureLifecycle

    init(lifecycle: CaptureLifecycle) {
        self.lifecycle = lifecycle
        super.init(contentRect: NSRect(x: 0, y: 0, width: 540, height: 520),
                   styleMask: [.titled, .closable, .resizable, .nonactivatingPanel, .utilityWindow],
                   backing: .buffered, defer: false)
        title = "Quick Capture"
        isFloatingPanel = true
        level = .floating
        hidesOnDeactivate = false
        becomesKeyOnlyIfNeeded = false
        isReleasedWhenClosed = false
        collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
    }

    override var canBecomeKey: Bool { true }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        handleCaptureKey(event) || super.performKeyEquivalent(with: event)
    }

    override func sendEvent(_ event: NSEvent) {
        if !handleCaptureKey(event) { super.sendEvent(event) }
    }

    private func handleCaptureKey(_ event: NSEvent) -> Bool {
        guard event.type == .keyDown else { return false }
        let flags = event.modifierFlags.intersection([.command, .control, .option, .shift])
        let enter = [kVK_Return, kVK_ANSI_KeypadEnter].contains(Int(event.keyCode))
        let action: (() -> Void)?
        switch (event.keyCode, flags) {
        case (UInt16(kVK_Escape), []): action = lifecycle.requestClose ?? { [weak self] in self?.performClose(nil) }
        case (_, .command) where enter: action = lifecycle.requestSubmit
        default: action = nil
        }
        guard let action else { return false }
        if !event.isARepeat { action() }
        return true
    }
}
