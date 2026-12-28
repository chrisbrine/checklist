import ChecklistOwner
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistNativeHandoff
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistWorkReview

/// Hold the signed POST, repeat its native action and compare the one journal ID with the eventual receipt.
@MainActor
final class WorkJournalTests: XCTestCase {
    private let ticket = WatchID("p", "t1")

    func testEveryWorkReviewAndHandoffCaseKeepsOneAdmission() async throws {
        let url = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/work-cases.json")
        let cases = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: url)).requireArray("cases")
        let held = HeldReplies()
        let fixture = try OwnerFixture { request, reply, service in
            switch (request.method, request.path) {
            case ("GET", "/v1/projects/p/tickets/t1"):
                OwnerFixture.respond(reply, data: Self.handoffTicket())
            case ("GET", "/v1/projects/p/sessions"):
                OwnerFixture.respond(reply, data: ["sessions": [Self.session(false), Self.session(true)]])
            case ("POST", _) where request.path.hasPrefix("/v1/commands/"):
                held.answer { OwnerFixture.accept(request, using: service, reply, data: ["recorded": true]) }
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let commands = try workCommands()
            for entry in cases {
                let name = try XCTUnwrap(entry["name"].string)
                let action = try prepare(name, commands: commands, client: fixture.client)
                XCTAssertEqual(action.intent.method, entry["method"].string, name)
                try await checkRepeat(action, entry: entry, fixture: fixture, scope: scope, held: held)
            }
        }
    }

    private func checkRepeat(
        _ action: OwnerAction, entry: WatchValue, fixture: OwnerFixture, scope: InstallationScope, held: HeldReplies
    ) async throws {
        let path = "/v1/commands/" + action.intent.method
        let count = fixture.requests(path).count
        let admissions = fixture.requests("/v1/command-admissions").count
        fixture.device.permit()
        let result = try await held.whileHeld({ try await action.send(using: fixture.client, scope: scope) }) {
            let request = try XCTUnwrap(fixture.requests(path).last)
            let id = try XCTUnwrap(request.headers["checklist-command-id"])
            for field in entry["required_fields"].array.compactMap(\.string) {
                XCTAssertNotNil(request.fields[field], "\(path) missing \(field)")
            }
            let repeated = try await action.send(using: fixture.client, scope: scope)
            XCTAssertEqual(repeated, .pending(id), path)
            let outstanding = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(outstanding, [id], path)
        }
        guard case .committed(let id, _) = result else { return XCTFail(path) }
        XCTAssertEqual(fixture.requests(path).last?.headers["checklist-command-id"], id)
        XCTAssertEqual(fixture.requests(path).count, count + 1, path)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1, path)
    }

    private typealias Command = (WorkReviewCommand, WorkReviewSnapshot)

    private func prepare(_ name: String, commands: [String: Command], client: ChecklistClient) throws -> OwnerAction {
        switch name {
        case "codex_handoff":
            let handoff = try XCTUnwrap(CodexHandoff(id: ticket, record: try decode(Self.handoffTicket())))
            return try handoff.target.action(using: client) { true }
        case "disconnect_conversation", "allow_conversation":
            let record = try decode(Self.session(name == "allow_conversation"))
            let access = try XCTUnwrap(ConversationAccess(ticket: ticket, record: record))
            return try access.action(using: client) { true }
        default:
            let (command, snapshot) = try XCTUnwrap(commands[name], name)
            let fields = try command.fields(snapshot: snapshot, direction: "fixture")
            return try OwnerAction(command.method, project: ticket.project, subject: ticket.id, fields: fields) {}
        }
    }

    private func decode(_ record: [String: Any]) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: record))
    }

    private nonisolated static func session(_ revoked: Bool) -> [String: Any] {
        ["id": revoked ? "revoked" : "connected", "project_id": "p", "provider": "codex", "role": "worker",
         "installation": "fixture", "state": revoked ? "revoked" : "connected", "owner_revoked": revoked,
         "authorization_generation": revoked ? "4" : "3", "revision": revoked ? 8 : 7]
    }

    private nonisolated static func handoffTicket() -> [String: Any] {
        ["id": "t1", "project_id": "p", "key": "P-1", "status_category": "active", "revision": 5,
         "codex_handoff": ["attempt_id": "attempt", "state": "unavailable"]]
    }

    private func snapshot(_ overrides: [String: WatchValue] = [:], attempt: WatchValue? = nil) -> WorkReviewSnapshot {
        var task: [String: WatchValue] = [
            "id": .string(ticket.id), "project_id": .string(ticket.project), "revision": .integer(5),
            "kind": .string("question"), "readiness": .string("ready"), "status_category": .string("queued"),
        ]
        task.merge(overrides) { _, new in new }
        task["active_attempt_id"] = attempt?["id"]
        let context: WatchValue = .object(["collections": .object(["attempts": .array([attempt].compactMap { $0 })])])
        return WorkReviewSnapshot(ticket: ticket, task: .object(task), context: context, health: .null)
    }

    private func attempt(review: Bool) -> WatchValue {
        var fields: [String: WatchValue] = [
            "id": .string("attempt"), "project_id": .string(ticket.project), "task_id": .string(ticket.id),
            "state": .string("active"), "revision": .integer(3), "phase": .string(review ? "review" : "implementation"),
            "claim_token": .string(String(repeating: "0", count: 64)),
        ]
        if review {
            fields["review_request_id"] = .string("review")
            fields["manifest_id"] = .string("submission")
            fields["gate"] = .string("review")
        }
        return .object(fields)
    }

    private func workCommands() throws -> [String: Command] {
        let record = attempt(review: false)
        let active = snapshot(["acceptance_revision": .integer(2)], attempt: record)
        let work = try XCTUnwrap(active.activeWorkAttempt)
        let credential = try XCTUnwrap(WorkCredential(record, ticket: ticket))
        let reply = WatchValue.object(record.fields.merging(["task": active.task]) { _, new in new })
        let original = try XCTUnwrap(WorkOriginalClaim(reply, command: UUID().uuidString, ticket: ticket))
        let artifact = try XCTUnwrap(WorkArtifact(.object([
            "id": .string("artifact"), "task_id": .string(ticket.id), "project_id": .string(ticket.project),
            "mode": .string("managed"), "availability": .string("available"), "revision": .integer(1),
            "sha256": .string(String(repeating: "a", count: 64)),
        ]), for: ticket))
        var commands = try reviewCommands()
        commands["start_work"] = (.start(policyRevision: 7), snapshot())
        commands["recover_claim"] = (.claimRecovery(work, original: original), active)
        commands["checkpoint"] = (.checkpoint(credential, progress: "Checked"), active)
        commands["submit_files"] = (.evidence(credential, .files([artifact])), active)
        commands["submit_decision"] = (.evidence(credential, .decision("Proceed")), active)
        commands["release_work"] = (.release(credential, reason: "Return to queue"), active)
        commands["acknowledge_rules"] = (.acknowledge("Read"), snapshot(["pending_policy_revision": .integer(8)]))
        commands["check_stopped"] = (.recover(work), active)
        return commands
    }

    private func reviewCommands() throws -> [String: Command] {
        let manifest = ["current_manifest_id": WatchValue.string("submission")]
        let submitted = snapshot(manifest)
        let request = try XCTUnwrap(WorkReviewRequest(.object([
            "id": .string("prior"), "project_id": .string(ticket.project), "task_id": .string(ticket.id),
            "manifest_id": .string("submission"), "gate": .string("review"), "state": .string("blocked"), "revision": .integer(4),
        ]), ticket: ticket, manifest: "submission"))
        let retry = ReviewRequestDraft(manifest: "submission", gate: "review", prior: request,
                                       reason: "New proof", reviewer: nil, supplemental: [])
        let finding: WatchValue = .object([
            "id": .string("finding"), "task_id": .string(ticket.id), "revision": .integer(8), "state": .string("open"),
        ])
        let review = attempt(review: true)
        let reviewer = try XCTUnwrap(WorkCredential(review, ticket: ticket))
        return [
            "complete_ticket": (.complete(accepted: nil), submitted),
            "retry_review": (.review(retry), submitted),
            "waive_finding": (.waive(.init(finding: finding, reason: "Accepted")), submitted),
            "release_prior_review": (.release(reviewer, reason: "Return"), snapshot(manifest, attempt: review)),
        ]
    }
}
