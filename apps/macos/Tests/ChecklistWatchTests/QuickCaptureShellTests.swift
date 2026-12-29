import AppKit
import Carbon.HIToolbox
import ChecklistQuickCapture
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTransport
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
import SwiftUI
import XCTest

@MainActor
final class QuickCaptureShellTests: XCTestCase {
    func testGlobalCaptureShortcutUsesLegacyChordAndRejectsTypingKeys() async throws {
        let record = QuickCaptureShortcut.record(keyCode: UInt16(kVK_ANSI_N),
                                                 flags: [.control, .option, .command], characters: "n")
        XCTAssertEqual(record, .standard)
        XCTAssertEqual(record?.display, "⌃⌥⌘N")
        XCTAssertNil(QuickCaptureShortcut.record(keyCode: UInt16(kVK_ANSI_N), flags: [.shift], characters: "N"))
        XCTAssertNil(QuickCaptureShortcut.record(keyCode: UInt16(kVK_Return), flags: [.command], characters: "\r"))
        XCTAssertNil(QuickCaptureShortcut.record(keyCode: UInt16(kVK_Escape), flags: [.option], characters: "Esc"))
    }

    func testCaptureInputKeepsExactLocalDeliveryIdentity() async throws {
        let input = QuickCaptureInput()
        let first = URL(fileURLWithPath: "/fixture/first.txt")
        let second = URL(fileURLWithPath: "/fixture/second.txt")
        let remote = try XCTUnwrap(URL(string: "https://example.invalid/remote.txt"))
        input.append(files: [first, first, remote])
        let firstDelivery = input.deliveries.first?.id
        input.append(files: [second, first])
        input.append(files: [])
        XCTAssertEqual(input.files, [first, second])
        XCTAssertEqual(input.deliveries.count, 2)
        XCTAssertEqual(input.deliveries.first?.id, firstDelivery)
        XCTAssertNotEqual(input.deliveries.last?.id, firstDelivery)
    }

    func testWorkspaceTextScaleKeepsFiniteClampedSteps() {
        XCTAssertEqual(WorkspaceTextScale.adjusted(.nan), 1)
        XCTAssertEqual(WorkspaceTextScale.adjusted(1, by: 0.1), 1.1)
        XCTAssertEqual(WorkspaceTextScale.adjusted(1.8, by: 0.1), 1.8)
        XCTAssertEqual(WorkspaceTextScale.adjusted(0.8, by: -0.1), 0.8)
    }

    func testFloatingPanelRoutesFileInputWithoutAWorkspaceWindow() async throws {
        let app = NSApplication.shared
        let policy = app.activationPolicy()
        app.setActivationPolicy(.prohibited)
        defer { app.setActivationPolicy(policy) }
        let existingWindows = Set(app.windows.map(ObjectIdentifier.init))
        let controller = QuickCaptureController(preferences: CaptureWithoutGlobalControls())
        let file = URL(fileURLWithPath: "/fixture/dropped-review.png")
        controller.show(files: [file])
        controller.configure(openMain: {}) { AnyView(Text("Synthetic Quick Capture fixture")) }
        let panel = try XCTUnwrap(app.windows.first {
            !existingWindows.contains(ObjectIdentifier($0)) && $0 is NSPanel && $0.title == "Quick Capture"
        })
        defer { if panel.isVisible { panel.performClose(nil) } }
        XCTAssertTrue(panel.canBecomeKey)
        XCTAssertEqual(panel.level, .floating)
        XCTAssertEqual(controller.input.files, [file])
        panel.performClose(nil)
        XCTAssertFalse(panel.isVisible)
        XCTAssertEqual(controller.input.files, [file])
    }
}

private final class CaptureWithoutGlobalControls: UserDefaults {
    override func object(forKey defaultName: String) -> Any? { false }
    override func string(forKey defaultName: String) -> String? { nil }
    override func set(_ value: Any?, forKey defaultName: String) {}
}
