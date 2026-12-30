@testable import ChecklistTestFixtures
@testable import ChecklistNeedsYou
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class ApprovalAndNoteTests: XCTestCase, @unchecked Sendable {
    func testScopedMentionRequiresAnExactChoiceAndUnchangedBody() async throws {
        let body = "For @fixture"
        let fixture = try mentionFixture(body: body)
        try await fixture.withSession { scope in
            let client = fixture.client
            let subject = NoteSubject.ticket(WatchID("p", "t"))
            let destination = try await OwnerNoteDestination.read(client, subject: subject)
            fixture.device.permit(3)
            let first = try await destination.prepareMentions(body: body, selections: [], client: client)
                .send(using: client, scope: scope)
            guard case .committed(_, let candidates) = first else { return XCTFail("Expected candidates") }
            let unresolved = try OwnerNoteMentions(candidates, subject: subject, body: body)
            XCTAssertFalse(unresolved.resolved)
            let chosen = try XCTUnwrap(unresolved.matches.first?.selection(0))
            let second = try await destination.prepareMentions(body: body, selections: [chosen], client: client)
                .send(using: client, scope: scope)
            guard case .committed(_, let resolved) = second else { return XCTFail("Expected resolved mention") }
            let mention = try OwnerNoteMentions(resolved, subject: subject, body: body)
            XCTAssertEqual(mention.resolvedNames, ["Fixture worker · mention-1"])
            XCTAssertThrowsError(try destination.action(body: body + ".", mentions: mention, client: client))
            let sent = try await destination.action(body: body, mentions: mention, client: client)
                .send(using: client, scope: scope)
            guard case .committed = sent else { return XCTFail("Expected signed note") }
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1)
        }
    }

    private func mentionFixture(body: String) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/tickets/t/context":
                OwnerFixture.respond(reply, data: ["owner_note_destination": [
                    "project_id": "p", "task_id": "t", "writable": true, "token": "route-1", "recipients": [],
                ]])
            case "/v1/commands/message_mentions_prepare":
                let target = ["kind": "session", "session_id": "mention-1", "authorization_generation": "2"]
                let other = ["kind": "ticket", "task_id": "other-ticket"]
                let chosen = (request.fields["selections"] as? [[String: Any]])?.first
                let prepared = chosen?["target"] as? [String: String] == target &&
                    chosen?["start"] as? Int == 4 && chosen?["end"] as? Int == 12
                var match: [String: Any] = [
                    "start": 4, "end": 12, "query": "fixture", "state": prepared ? "resolved" : "ambiguous",
                    "candidates": [["project_id": "p", "label": "Fixture worker", "target": target],
                                   ["project_id": "p", "key": "PX-9", "target": other]],
                ]
                if prepared { match["target"] = target }
                var data: [String: Any] = [
                    "state": prepared ? "prepared" : "needs_selection", "parser": "ordinary-mentions-1",
                    "body_sha256": Data(body.utf8).ownerDigest, "tokens": [match],
                ]
                if prepared { data["mention_target"] = "fixture-mention-route" }
                OwnerFixture.accept(request, using: service, reply, data: data)
            case "/v1/commands/message_send":
                OwnerFixture.accept(request, using: service, reply, data: ["id": "note-1"],
                                    allowed: request.fields["mention_target"] as? String == "fixture-mention-route" &&
                                        request.fields["body"] as? String == body)
            default: return false
            }
            return true
        }
    }

}

extension ApprovalAndNoteTests {
    func testMachineGrantPinsFingerprintProviderAndWorkspaceBeforeSigning() async throws {
        let revisions = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return false }
            var row = fixtureEntry("approval", "approval-1")
            row["approval"] = [
                "id": "approval-1", "project_id": "p", "purpose": "machine_enroll",
                "target": ["issuer_id": "machine-1", "purpose": "machine_attestation",
                           "fingerprint": revisions.values.last ?? fixtureDigest],
                "machine": ["providers": ["codex", "claude"], "workspaces": [
                    ["id": "workspace", "project_id": "p", "root_ref": "root", "binding_scope": "scope",
                     "root_fingerprint": fixtureDigest, "permission": "write", "capabilities": ["task_get", "message_send"]],
                ]],
            ]
            OwnerFixture.respond(reply, data: ["owner_inbox": ["rows": [row]]])
            return true
        }
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(fixtureEntry("approval", "approval-1")))
            let approval = try await OwnerApproval.read(fixture.client, entry: entry)
            let action = try approval.action(client: fixture.client)
            XCTAssertEqual(action.intent.method, "POST /v1/auth/machines/enrollments")
            XCTAssertEqual(action.intent.route, ["v1", "auth", "machines", "enrollments"])
            XCTAssertNil(action.intent.target.projectID)
            let fields = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
            XCTAssertEqual(fields["target"]["fingerprint"].string, fixtureDigest)
            XCTAssertEqual(fields["machine"]["providers"].array.compactMap(\.string), ["claude", "codex"])
            XCTAssertEqual(fields["machine"]["workspaces"].array.first?["project_id"].string, "p")
            XCTAssertEqual(fields["machine"]["workspaces"].array.first?["permission"].string, "write")
            XCTAssertEqual(fields["machine"]["workspaces"].array.first?["capabilities"].array, [.string("full")])
            let restricted = try approval.action(client: fixture.client, useRequestedCapabilities: true)
            let scoped = try JSONDecoder().decode(WatchValue.self, from: restricted.intent.arguments)
            XCTAssertEqual(scoped["machine"]["workspaces"].array.first?["capabilities"].array,
                           [.string("message_send"), .string("task_get")])
            try await action.verify()
            revisions.add(String(repeating: "b", count: 64))
            do {
                try await action.verify()
                XCTFail("A different key passed the displayed grant fence")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }

            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testInstallationGrantPathsAndOneUseHandoffMatchRustEnrollmentFixtures() async throws {
        // identity/gates.rs tests the added owner and owner signing successor.
        // identity/routes.rs uses the same null scope and enrollment reply for machines.
        let paths = ["/v1/auth/owner/enrollments", "/v1/auth/machines/enrollments", "/v1/auth/issuers/mock-owner/key-approvals"]
        let methods = paths.prefix(2).map { "POST \($0)" } + ["POST /v1/auth/issuers/{id}/key-approvals"]
        let purposes = ["additional_owner", "machine_enroll", "owner_key_rotation"]
        let approvalID = UUID().uuidString.lowercased()
        let pairingCode = ScriptedService.randomSecret()
        let receipts = Record<String>()
        let fixture = try installationGrantFixture(paths: paths, purposes: purposes, approvalID: approvalID,
                                                   pairingCode: pairingCode, receipts: receipts)
        try await fixture.withSession { scope in
            for (index, purpose) in purposes.enumerated() {
                var row = fixtureEntry("approval", purpose)
                row["project_id"] = NSNull()
                row["project_name"] = nil
                let entry = try InboxEntry(wire(row))
                let approval = try await OwnerApproval.read(fixture.client, entry: entry)
                let action = try approval.action(client: fixture.client)
                XCTAssertEqual(action.intent.method, methods[index])
                if index == 2 {
                    await assertMismatchedIssuer(method: methods[index], intent: action.intent, using: fixture.client)
                }
                fixture.device.permit()
                let (result, handoff) = try await approval.send(using: fixture.client, scope: scope)
                guard case .committed(_, let data) = result else { return XCTFail("Expected a signed grant receipt") }
                XCTAssertEqual(handoff?.approvalID, approvalID)
                XCTAssertTrue(handoff?.code == pairingCode)
                XCTAssertEqual(data["code"], .null)
                let replay = try await OwnerResult.recover(result.id, project: nil, using: fixture.client, scope: scope)
                guard case .committed(_, let replayData) = replay else { return XCTFail("Expected retained receipt") }
                XCTAssertEqual(replayData["code"], .null)
            }
            let challenges = fixture.requests("/v1/auth/owner/challenges")
            XCTAssertEqual(challenges.compactMap { $0.fields["method"] as? String }, methods)
            XCTAssertTrue(challenges.allSatisfy { $0.fields["project_id"] == nil })
            XCTAssertFalse(fixture.vault.readAllJournals().contains { $0.range(of: Data(pairingCode.utf8)) != nil })
        }
    }

    private func installationGrantFixture(paths: [String], purposes: [String], approvalID: String,
                                          pairingCode: String, receipts: Record<String>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            if request.path == "/v1/workspace" {
                let args = URLComponents(string: "https://fixture.invalid/?" + (request.query ?? ""))?.queryItems ?? []
                guard !args.contains(where: { $0.name == "owner_inbox_project_id" }),
                      let purpose = args.first(where: { $0.name == "owner_inbox_id" })?.value,
                      let index = purposes.firstIndex(of: purpose) else { return false }
                var row = fixtureEntry("approval", purpose)
                row["project_id"] = NSNull()
                row["project_name"] = nil
                var key: [String: Any] = ["issuer_id": ["second-owner", "machine-1", "mock-owner"][index],
                    "fingerprint": fixtureDigest, "purpose": index == 1 ? "machine_attestation" : "owner_signing"]
                key["generation"] = index == 2 ? "2" as Any : NSNull()
                row["approval"] = ["id": purpose, "project_id": NSNull(), "purpose": purpose, "target": key,
                    "machine": index == 1 ? ["providers": ["codex"], "workspaces": []] as Any : NSNull()]
                OwnerFixture.respond(reply, data: ["owner_inbox": ["rows": [row]]])
                return true
            }
            if let index = paths.firstIndex(of: request.path) {
                let key = request.fields["target"] as? [String: Any]
                let machine = request.fields["machine"] as? [String: Any]
                guard request.method == "POST", request.fields["project_id"] == nil,
                      request.fields["purpose"] as? String == purposes[index],
                      index == 2 ? key?["generation"] as? String == "2" : key?["generation"] == nil,
                      index == 1 ? (machine?["workspaces"] as? [Any])?.isEmpty == true : request.fields["machine"] is NSNull,
                      service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else { return false }
                receipts.add(id)
                reply.json(["data": ["approval_id": approvalID, "code": pairingCode], "command_id": id,
                            "command_outcome": "succeeded"], headers: ["Cache-Control": "no-store"])
                return true
            }
            if request.method == "GET", let id = receipts.values.first(where: { request.path == "/v1/commands/" + $0 }) {
                reply.json(OwnerFixture.receipt(id, data: ["approval_id": approvalID]))
                return true
            }
            return false
        }
    }

    private func assertMismatchedIssuer(method: String, intent: OwnerIntent, using client: ChecklistClient) async {
        let mismatched = OwnerIntent(method: method, target: intent.target, arguments: intent.arguments,
                                     route: ["v1", "auth", "issuers", "other-owner", "key-approvals"])
        do {
            _ = try await client.sendOwnerCommand(mismatched, verifyTarget: {})
            XCTFail("An issuer mismatch reached the approval route")
        } catch { XCTAssertEqual(error as? ClientError, .invalidRequest) }
    }

    func testNotesBindResolvedDestinationAndProtectedDirection() async throws {
        let generations = Record<String>()
        let fixture = try noteDestinationFixture(generations: generations)
        try await fixture.withSession { scope in
            let client = fixture.client
            let subject = NoteSubject.ticket(WatchID("p", "t"))
            let shown = try await OwnerNoteDestination.read(client, subject: subject)
            let holder = try XCTUnwrap(shown.recipients.first)
            let explicit = try shown.action(body: "Exact destination", routing: .init(exact: holder), client: client)
            generations.add("4")
            do {
                _ = try await explicit.send(using: client, scope: scope)
                XCTFail("Recipient generation changed")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            let current = try await OwnerNoteDestination.read(client, subject: subject)
            let currentHolder = try XCTUnwrap(current.recipients.first)
            XCTAssertThrowsError(try current.action(body: "Forbidden route", routing: .init(audience: "holder", direction: true), client: client))
            fixture.device.permit(4)
            let exactResult = try await current.action(body: "Confirmed destination", routing: .init(exact: currentHolder),
                                                       client: client).send(using: client, scope: scope)
            guard case .committed(_, let exactData) = exactResult else { return XCTFail("Expected note receipt") }
            XCTAssertEqual(OwnerDelivery.rows(exactData).first?.name, "holder")
            let trusted = try await current.action(body: "Owner direction", routing: .init(direction: true), client: client)
                .send(using: client, scope: scope)
            guard case .committed(_, let trustedData) = trusted else { return XCTFail("Expected direction receipt") }
            XCTAssertEqual(trustedData["origin"].string, "human_ui")
            _ = try await current.action(body: "Correction", routing: .init(correction: "note"), client: client)
                .send(using: client, scope: scope)
            let triage = try await OwnerNoteDestination.read(client, subject: .triage(WatchID("p", "triage-1")))
            _ = try await triage.action(body: "Triage note", client: client).send(using: client, scope: scope)
            assertNoteWrites(fixture.requests("/v1/commands/message_send"))
        }
    }

    private func noteDestinationFixture(generations: Record<String>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/tickets/t/context", "/v1/projects/p/triages":
                let generation = generations.values.last ?? "2"
                let resource = request.path.hasSuffix("/triages") ? "triage_id" : "task_id"
                OwnerFixture.respond(reply, data: ["owner_note_destination": [
                    "project_id": "p", resource: resource == "triage_id" ? "triage-1" : "t", "writable": true,
                    "token": "destination-\(generation)",
                    "recipients": [
                        ["session_id": "holder", "authorization_generation": generation, "display": "Fixture holder", "role": "holder"],
                        ["session_id": "orchestrator", "authorization_generation": "3", "display": "Fixture orchestrator",
                         "role": "triage_orchestrator"],
                    ],
                ]])
            case "/v1/commands/message_send":
                let id = request.fields["requires_action"] as? Bool == true ? "direction" : "note"
                OwnerFixture.accept(request, using: service, reply, data: [
                    "id": id, "origin": "human_ui", "deliveries": [
                        ["id": "delivery", "recipient_session_id": "holder", "state": "queued"],
                    ],
                ], allowed: request.fields["origin"] == nil && request.fields["actor"] == nil)
            default: return false
            }
            return true
        }
    }

    private func assertNoteWrites(_ writes: [LoopbackHTTPS.Request]) {
        XCTAssertEqual(writes.count, 4)
        XCTAssertEqual(writes[0].fields["recipient"] as? [String: String], ["kind": "session", "session_id": "holder"])
        XCTAssertEqual(writes[0].fields["expected_recipient_generation"] as? String, "4")
        XCTAssertEqual(writes[1].fields["requires_action"] as? Bool, true)
        XCTAssertNil(writes[1].fields["recipient"])
        XCTAssertEqual(writes[1].fields["expected_destination"] as? String, "destination-4")
        XCTAssertEqual(writes[2].fields["correction_of"] as? String, "note")
        XCTAssertEqual(writes[3].fields["triage_id"] as? String, "triage-1")
        XCTAssertTrue(writes.allSatisfy { $0.fields["origin"] == nil })
    }
}

extension ApprovalAndNoteTests {
    func testRichNoteCompanionPreservesTheExactManagedAttachment() throws {
        let digest = String(repeating: "a", count: 64)
        let ticket = WatchID("p", "t")
        let row = try wire(["project_id": "p", "task_id": "t", "id": "original", "name": "art@2x.png",
                            "mime_type": "image/png", "mode": "managed", "availability": "available",
                            "unlinked": false, "sha256": digest, "revision": 3])
        XCTAssertNil(OwnerNoteAttachment(row, ticket: .init("q", "t")))
        let attachment = try XCTUnwrap(OwnerNoteAttachment(row, ticket: ticket))
        let companion = OwnerNoteCompanion(text: "Inspect this artwork.", attachments: [attachment])
        XCTAssertEqual(companion.body, "Inspect this artwork.\n\nAttachment: art＠2x.png")
        let block = try XCTUnwrap(companion.content["blocks"].array.last)
        XCTAssertEqual(block["media_kind"].string, "image")
        XCTAssertEqual(block["attachment_ref"], .object(["attachment_id": .string("original"),
                                                         "sha256": .string(digest), "representation": .string("original")]))
    }
}
