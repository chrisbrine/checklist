import AppKit
import SwiftUI
import XCTest
@testable import ChecklistIntegrations

@MainActor
final class AccountCompletionTests: XCTestCase {
    func testConnectedWizardOnlyFinishesAndPointsToProjectSettings() async throws {
        let account = IntegrationConnection(id: "acct", providerID: "github", accountDisplay: "Game studio")
        try await checkCompletion(.connected(connection: account, scopeCount: 1))
    }

    func testRecoveredConnectionHasTheSameFinishAction() async throws {
        try await checkCompletion(.recoveredSuccess("Connected."))
    }

    private func checkCompletion(_ outcome: AccountValidationOutcome) async throws {
        _ = NSApplication.shared
        let client = FakeIntegrationsClient()
        let model = AddAccountViewModel(client: client, providers: [IntegrationTestFixtures.githubManifest()])
        model.outcome = outcome
        var completions: [Bool] = []
        let wizard = AddAccountWizardSheet(model: model) { completions.append($0) }
        let host = NSHostingView(rootView: wizard)
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 580, height: 360),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        publishElements(true)
        defer { publishElements(false); window.close() }
        host.layoutSubtreeIfNeeded()

        try await wait { accessibilityElements(host).contains { isDone($0) } }
        let elements = accessibilityElements(host)
        let buttons = elements.filter { read("accessibilityRole", $0) as? String == NSAccessibility.Role.button.rawValue }
        let text = elements.flatMap { node in
            ["accessibilityLabel", "accessibilityTitle", "accessibilityValue"].compactMap { read($0, node) as? String }
        }
        XCTAssertTrue(text.contains { $0.contains("Project Settings → Work → Integrations") }, "\(text)")
        XCTAssertEqual(buttons.count, 1, "\(text)")
        let done = try XCTUnwrap(buttons.first { isDone($0) }, "\(text)")
        XCTAssertTrue(completions.isEmpty)
        _ = (done as AnyObject).accessibilityPerformPress()
        try await wait { !completions.isEmpty }
        XCTAssertEqual(completions, [false])
        XCTAssertTrue(client.startedChecks.isEmpty)
    }

    private func isDone(_ element: NSObject) -> Bool {
        ["accessibilityTitle", "accessibilityLabel"].contains { read($0, element) as? String == "Done" }
    }

    private func wait(until ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !ready(), ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
    }

    private func publishElements(_ enabled: Bool) {
        NSApplication.shared.perform(NSSelectorFromString("accessibilitySetValue:forAttribute:"),
                                     with: NSNumber(value: enabled), with: "AXEnhancedUserInterface" as NSString)
    }

    private func accessibilityElements(_ root: NSView) -> [NSObject] {
        var elements: [NSObject] = [], pending: [NSObject] = [root]
        while let node = pending.popLast(), elements.count < 200 {
            elements.append(node)
            pending.append(contentsOf: read("accessibilityChildren", node) as? [NSObject] ?? [])
        }
        return elements
    }

    private func read(_ key: String, _ node: NSObject) -> Any? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key)
    }
}
