@testable import ChecklistOverview
import ChecklistQuickCapture
@testable import ChecklistApp
@testable import ChecklistTransport
import Foundation
import os
import XCTest

@MainActor
final class AuditRegressionTests: XCTestCase {
    func testRegisteredCaptureShortcutUnregistersExactlyOnceOnDeinit() {
        let registration = FakeShortcutRegistration()
        var holder: RegisteredCaptureShortcut? = RegisteredCaptureShortcut(registration: registration)
        XCTAssertNotNil(holder)
        XCTAssertEqual(registration.unregisterCount, 0)
        holder = nil
        XCTAssertEqual(registration.unregisterCount, 1, "Deinit must unregister Carbon hotkey registration")

        let second = FakeShortcutRegistration()
        var explicit: RegisteredCaptureShortcut? = RegisteredCaptureShortcut(registration: second)
        explicit?.unregister()
        explicit = nil
        XCTAssertEqual(second.unregisterCount, 1, "Explicit unregister + deinit must remain idempotent")
    }

    func testWorkspaceWindowRegistryPrunesClosedWindowSuites() {
        let defaults = SuiteTrackingDefaults()
        let registry = WorkspaceWindowRegistry(defaults: defaults)
        let firstID = UUID()
        let secondID = UUID()
        let first = registry.window(firstID)
        registry.attach(first)
        registry.detach(first)
        let second = registry.window(secondID)
        registry.attach(second)
        registry.detach(second)
        let firstSuite = WorkspaceWindowRegistry.suiteName(for: firstID)
        let secondSuite = WorkspaceWindowRegistry.suiteName(for: secondID)
        XCTAssertTrue(defaults.removedSuites.contains(firstSuite), "Closed inactive secondary suite must be pruned")
        XCTAssertFalse(defaults.removedSuites.contains(secondSuite), "Most recent workspace suite stays available for reopen")
    }

    func testSSEEntityFamilyRulesPreventUnrelatedFanOut() {
        let taskEdit = ResourceInvalidation(id: "e1", projectID: "p", entityID: "t1", entityKind: "task", kind: "updated", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertFalse(ProjectionInvalidationRules.changesOwnerInbox(taskEdit))
        XCTAssertFalse(ProjectionInvalidationRules.changesAdmission(taskEdit))
        XCTAssertFalse(ProjectionInvalidationRules.changesOrchestrator(taskEdit))
        XCTAssertEqual(ProjectionInvalidationRules.desktopAlertCategories(for: taskEdit), [.tickets])

        let requestEvent = ResourceInvalidation(id: "e2", projectID: "p", entityID: "r1", entityKind: "human_request", kind: "created", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertTrue(ProjectionInvalidationRules.changesOwnerInbox(requestEvent))
        XCTAssertEqual(ProjectionInvalidationRules.desktopAlertCategories(for: requestEvent), [.requests])

        let mediaEvent = ResourceInvalidation(id: "e3", projectID: "p", entityID: "m1", entityKind: "media_round", kind: "updated", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertFalse(ProjectionInvalidationRules.changesOwnerInbox(mediaEvent, includesMedia: false))
        XCTAssertTrue(ProjectionInvalidationRules.changesOwnerInbox(mediaEvent, includesMedia: true))
        XCTAssertEqual(ProjectionInvalidationRules.desktopAlertCategories(for: mediaEvent), [.media])

        let agentEvent = ResourceInvalidation(id: "e4", projectID: "p", entityID: "a1", entityKind: "agent", kind: "heartbeat", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertFalse(ProjectionInvalidationRules.changesDesktopAlerts(agentEvent))
    }

    func testAgentDatesLocalFormatsWithCurrentTimeZone() throws {
        let display = try XCTUnwrap(AgentDates.local.format("2026-12-28T23:00:00Z"))
        XCTAssertFalse(display.short.isEmpty)
        XCTAssertTrue(display.full.contains(":"))
    }
}

private final class FakeShortcutRegistration: CaptureShortcutRegistration, @unchecked Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (count: 0, unregistered: false))
    var unregisterCount: Int { state.withLock { $0.count } }

    func unregister() {
        state.withLock {
            guard !$0.unregistered else { return }
            $0.unregistered = true
            $0.count += 1
        }
    }
}

private final class SuiteTrackingDefaults: UserDefaults {
    private let state = OSAllocatedUnfairLock(initialState: (strings: [String: String](), arrays: [String: [String]](), removed: [String]()))
    var removedSuites: [String] { state.withLock { $0.removed } }

    override func set(_ value: Any?, forKey defaultName: String) {
        let text = value as? String
        let array = value as? [String]
        state.withLock {
            if let text { $0.strings[defaultName] = text }
            else if let array { $0.arrays[defaultName] = array }
        }
    }

    override func string(forKey defaultName: String) -> String? { state.withLock { $0.strings[defaultName] } }
    override func stringArray(forKey defaultName: String) -> [String]? { state.withLock { $0.arrays[defaultName] } }

    override func removePersistentDomain(forName domainName: String) {
        state.withLock { $0.removed.append(domainName) }
    }
}
