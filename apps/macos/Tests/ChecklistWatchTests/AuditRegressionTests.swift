import ChecklistTestFixtures
import AppKit
@testable import ChecklistOverview
import ChecklistQuickCapture
@testable import ChecklistCapture
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistGroups
@testable import ChecklistMedia
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
@testable import ChecklistTransport
import Foundation
import os
import SwiftUI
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

    func testOrchestratorAndInboxRulesCoverServerSessionSubmitAndPurgeEvents() {
        for kind in ["checklist_orchestrator_designated", "checklist_orchestrator_revoked",
                     "checklist_orchestrator_answer_applied", "session_updated"] {
            let scoped = ResourceInvalidation(id: "s-\(kind)", projectID: "p", entityID: "sess-1", entityKind: "session", kind: kind, revision: 1, occurredAt: nil, delivery: nil)
            XCTAssertTrue(ProjectionInvalidationRules.changesOrchestrator(scoped), "Expected \(kind) to refresh orchestrator")
        }
        let globalSession = ResourceInvalidation(id: "s-global", projectID: nil, entityID: "sess-1", entityKind: "session", kind: "session_updated", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertTrue(ProjectionInvalidationRules.changesOrchestrator(globalSession))

        let backup = ResourceInvalidation(id: "b-1", projectID: "p", entityID: "b1", entityKind: "backup", kind: "backup_completed", revision: 1, occurredAt: nil, delivery: nil)
        XCTAssertFalse(ProjectionInvalidationRules.changesOrchestrator(backup))

        for kind in ["work_submitted", "task_purged"] {
            let ev = ResourceInvalidation(id: "t-\(kind)", projectID: "p", entityID: "t1", entityKind: "task", kind: kind, revision: 2, occurredAt: nil, delivery: nil)
            XCTAssertTrue(ProjectionInvalidationRules.changesOwnerInbox(ev), "Expected \(kind) to refresh owner inbox")
            XCTAssertEqual(ProjectionInvalidationRules.desktopAlertCategories(for: ev), [.requests, .tickets])
        }
    }

    func testAgentDatesPropagatesExplicitCalendarToFormatter() throws {
        var gregorian = Calendar(identifier: .gregorian)
        gregorian.timeZone = TimeZone(secondsFromGMT: 0)!
        var japanese = Calendar(identifier: .japanese)
        japanese.timeZone = TimeZone(secondsFromGMT: 0)!
        let now = Date(timeIntervalSince1970: 1_798_500_000)
        let gDisplay = try XCTUnwrap(AgentDates(calendar: gregorian).format("2026-12-28T12:00:00Z", now: now))
        let jDisplay = try XCTUnwrap(AgentDates(calendar: japanese).format("2026-12-28T12:00:00Z", now: now))
        XCTAssertTrue(gDisplay.full.contains("2026"))
        XCTAssertFalse(jDisplay.full.contains("2026"), "Non-Gregorian calendar must be propagated to DateFormatter")
    }

    func testWorkspaceAdmissionBarHandlesBackgroundOwnerCommandNotificationOnMainActor() async throws {
        let admissionReads = Record<Int>()
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/workspace", request.query?.contains("surface=admission") == true else { return false }
            admissionReads.add(1)
            reply.json(["data": ["workspace_version": 1, "surface": "admission", "write_admission": "writable",
                                 "pending_count": 0, "pending": [], "last_change": NSNull()]],
                       headers: ["Cache-Control": "no-store"])
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }

        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 480, height: 80),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: WorkspaceAdmissionBar(watcher: model))
        window.displayIfNeeded()
        defer { window.contentView = nil; window.close() }

        try await waitForWatch { admissionReads.values.count >= 1 }
        let before = admissionReads.values.count

        let client = fixture.client
        await Task.detached {
            XCTAssertFalse(Thread.isMainThread, "Must post from a non-main executor thread like ChecklistClient actor")
            NotificationCenter.default.post(name: ChecklistClient.ownerCommandChanged, object: client)
        }.value

        try await waitForWatch { admissionReads.values.count > before }
        await fixture.client.close()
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
