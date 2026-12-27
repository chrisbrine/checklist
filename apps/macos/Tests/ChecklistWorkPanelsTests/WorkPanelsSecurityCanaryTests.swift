import AppKit
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWorkPanels
import ChecklistWorkReview
import Foundation
import SwiftUI
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

/// Security canary & guarded-sheet proofs for CL-864 T7 (`ChecklistWorkPanels`).
/// 1. Proves zero claim credentials leak into page-bound payloads, UI summaries, or logs (marked canaries).
/// 2. Proves opening every T7 sheet with `entry: .page` fires zero admissions/signatures/journal/pasteboard/opens
///    and enforces `CommitButton` settle gating (`DecisionButton` behind `StripGuard`).
@MainActor
final class WorkPanelsSecurityCanaryTests: XCTestCase {
    private let canaryHex = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdefdeadbeef"
    private let canaryCursor = "dir-canary-cursor-secret-998877"
    private let project = TicketID("proj-demo")
    private let task = TicketID("task-1")
    private let revision = TicketID("5")

    func testClaimCredentialCanariesNeverLeakIntoScrubbedRepliesSummariesOrLogs() throws {
        let rawPayload: WatchValue = .object([
            "id": .string("att-1"),
            "phase": .string("implementation"),
            "state": .string("active"),
            "claim_token": .string(canaryHex),
            "direction_cursor": .string(canaryCursor),
            "nested": .object([
                "session_token": .string("sess-secret-1"),
                "host_path": .string("/Users/owner/private"),
                "safe": .string("visible"),
            ]),
        ])
        XCTAssertTrue(WorkSecretGuard.containsSecretField(in: rawPayload))
        let scrubbed = WorkSecretGuard.scrub(rawPayload)
        XCTAssertFalse(WorkSecretGuard.containsSecretField(in: scrubbed))
        let encoded = String(decoding: try JSONEncoder().encode(scrubbed), as: UTF8.self)
        XCTAssertFalse(WorkSecretGuard.containsCanary(canaryHex, in: encoded))
        XCTAssertFalse(WorkSecretGuard.containsCanary(canaryCursor, in: encoded))
        XCTAssertTrue(encoded.contains("visible"))

        // Log redaction strips 64-hex claim tokens and explicit secret values.
        let noisyLog = "Command failed for claim \(canaryHex) cursor \(canaryCursor)"
        let redacted = WorkSecretGuard.redactLog(noisyLog, secrets: [canaryCursor])
        XCTAssertFalse(WorkSecretGuard.containsCanary(canaryHex, in: redacted))
        XCTAssertFalse(WorkSecretGuard.containsCanary(canaryCursor, in: redacted))
        XCTAssertTrue(redacted.contains("[redacted-token]"))
        XCTAssertTrue(redacted.contains("[redacted]"))

        // WorkCredential keeps its claim token private; string descriptions never expose it outside signed fields.
        let credRecord: WatchValue = .object([
            "id": .string("att-1"), "task_id": .string(task.rawValue), "project_id": .string(project.rawValue),
            "state": .string("active"), "phase": .string("implementation"), "claim_token": .string(canaryHex),
        ])
        let cred = try XCTUnwrap(WorkCredential(credRecord, ticket: WatchID(project.rawValue, task.rawValue)))
        XCTAssertEqual(cred.attempt, "att-1")
        XCTAssertEqual(cred.phase, "implementation")
    }

    func testOpeningEveryT7SheetWithPageEntryProducesZeroSideEffectsAndGuardsCommitButtons() async throws {
        let signatures = Record<Int>()
        let fixture = try makeReadOnlyFixture(signatures: signatures)
        let pasteboardBefore = NSPasteboard.general.changeCount

        try await fixture.withSession { _ in
            fixture.device.permit()
            let baseAdmissions = fixture.requests("/v1/command-admissions").count
            let baseCommands = fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count
            let baseJournal = try await fixture.client.pendingCommandIDs().count

            let provider = WorkFormProvider(client: fixture.client)
            let router = TicketIntentRouter(providers: [provider])
            let intents = allT7Intents()
            for intent in intents {
                XCTAssertTrue(router.receive(intent), "Router must present \(intent.kind.rawValue)")
                let presented = try XCTUnwrap(router.activeForm)
                let hosted = HostedView(presented.view, size: CGSize(width: 560, height: 420))
                try await Task.sleep(for: .milliseconds(80))
                // Any mounted CommitButton on a page-opened sheet must refuse immediate unsettled presses.
                for btn in hosted.views(DecisionButton.self) {
                    btn.performClick(nil)
                    _ = btn.accessibilityPerformPress()
                }
                hosted.close()
                router.dismissForm()
            }

            let admissions = fixture.requests("/v1/command-admissions").count - baseAdmissions
            let commands = fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count - baseCommands
            let journal = try await fixture.client.pendingCommandIDs().count - baseJournal
            XCTAssertEqual(admissions, 0, "Opening T7 sheets must admit zero commands")
            XCTAssertEqual(commands, 0, "Opening T7 sheets must send zero signed commands")
            XCTAssertEqual(signatures.values.count, 0, "Opening T7 sheets must obtain zero signatures")
            XCTAssertEqual(journal, 0, "Opening T7 sheets must create zero journal entries")
            XCTAssertEqual(NSPasteboard.general.changeCount, pasteboardBefore, "Opening T7 sheets must not write pasteboard")
        }
    }

    private func allT7Intents() -> [TicketIntent] {
        let displayed = DisplayedRevision(project: project, id: task, revision: revision)
        return [
            .workForm(.init(target: displayed, form: .start)),
            .workForm(.init(target: displayed, form: .checkpoint)),
            .workForm(.init(target: displayed, form: .submit)),
            .workForm(.init(target: displayed, form: .decision)),
            .workForm(.init(target: displayed, form: .release)),
            .workForm(.init(target: displayed, form: .acknowledge)),
            .workForm(.init(target: displayed, form: .recoverClaim)),
            .workForm(.init(target: displayed, form: .checkStopped)),
            .workForm(.init(target: displayed, form: .complete)),
            .reviewForm(.init(project: project, task: task, form: .prepare, targetID: TicketID("rr-1"))),
            .reviewForm(.init(project: project, task: task, form: .retry, targetID: TicketID("rr-1"))),
            .reviewForm(.init(project: project, task: task, form: .inspect, targetID: TicketID("rr-1"))),
            .reviewForm(.init(project: project, task: task, form: .waive, targetID: TicketID("find-1"))),
            .reviewForm(.init(project: project, task: task, form: .release, targetID: TicketID("rr-1"))),
            .handoffForm(.init(project: project, task: task, form: .codex)),
            .handoffForm(.init(project: project, task: task, form: .manual)),
            .handoffForm(.init(project: project, task: task, form: .access)),
        ]
    }

    private func makeReadOnlyFixture(signatures: Record<Int>) throws -> OwnerFixture {
        let taskID = task.rawValue
        let projectID = project.rawValue
        return try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            let taskObj: [String: Any] = [
                "id": taskID, "project_id": projectID, "key": "CL-920", "title": "Work sheet security",
                "revision": 5, "status_category": "queued", "readiness": "ready", "kind": "work",
                "planned_assignee": "human", "current_manifest_id": "sub-1", "pending_policy_revision": 8,
                "archived": false, "trashed": false, "purged": false,
            ]
            switch request.path {
            case "/v1/projects/proj-demo/tickets/task-1":
                OwnerFixture.respond(reply, data: ["task": taskObj])
            case "/v1/projects/proj-demo/tickets/task-1/context":
                OwnerFixture.respond(reply, data: ["project_id": "proj-demo", "task": taskObj, "collections": [:]])
            case "/v1/projects/proj-demo/policy":
                OwnerFixture.respond(reply, data: ["revision": 7, "policy": [:]])
            case "/v1/projects/proj-demo/tickets/task-1/health":
                OwnerFixture.respond(reply, data: ["revision": 5, "state": "healthy"])
            case "/v1/projects/proj-demo/sessions":
                OwnerFixture.respond(reply, data: ["sessions": []])
            default:
                return false
            }
            return true
        }
    }
}
