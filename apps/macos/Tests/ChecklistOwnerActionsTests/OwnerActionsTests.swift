import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

final class OwnerActionsTests: XCTestCase, @unchecked Sendable {
    func testSettledDraftsRetirePastCapacityAndEvidenceDraftSurvivesRelaunch() async throws {
        let answersPath = "/v1/commands/human_request_answer"
        let fixture = try OwnerFixture { request, reply, service in
            if request.path.hasPrefix("/v1/projects/p/requests/") {
                let id = String(request.path.split(separator: "/").last ?? "")
                var row = requestRow(withReview: id == "request-1")
                row["id"] = id
                OwnerFixture.respond(reply, data: row)
                return true
            }
            if request.path == "/v1/projects/p/review-requests/review-1/context" {
                OwnerFixture.respond(reply, data: reviewContext())
                return true
            }
            guard request.path == answersPath, let id = request.fields["request_id"] as? String else { return false }
            if id == "unresolved" {
                guard service.verifiesCommand(request, projectIDInBody: true) else { return false }
                reply.drop()
            } else {
                OwnerFixture.accept(request, using: service, reply, data: ["id": id, "state": "answered"])
            }
            return true
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let evidence = try await OwnerRequest.read(client, entry: reviewEntry())
            let draft = RequestDraft(text: ["notes": "Synthetic draft"], selections: ["check": ["passed"]])
            let bytes = try JSONEncoder().encode(draft)
            try await client.saveDraft(bytes, target: evidence.draftScope)

            fixture.device.permit(35)
            for index in 0..<34 {
                let entry = try InboxEntry(wire(fixtureEntry("request", "settled-\(index)")))
                let request = try await OwnerRequest.read(client, entry: entry)
                try await client.saveDraft(bytes, target: request.draftScope)
                let result = try await request.action(.answer, draft: draft, inspected: [], client: client)
                    .send(using: client, scope: scope, feature: .init(scope: request.draftScope))
                let retired = try await request.consume(result, using: client)
                XCTAssertTrue(retired)
                let saved = try await client.draft(for: request.draftScope)
                XCTAssertNil(saved)
            }
            let unresolved = try await OwnerRequest.read(client, entry: InboxEntry(wire(fixtureEntry("request", "unresolved"))))
            try await client.saveDraft(bytes, target: unresolved.draftScope)
            let pending = try await unresolved.action(.answer, draft: draft, inspected: [], client: client)
                .send(using: client, scope: scope, feature: .init(scope: unresolved.draftScope))
            guard case .pending = pending else { return XCTFail("Expected unobserved result") }
            do {
                try await client.retireFeature(unresolved.draftScope, commandID: pending.id, removeDraft: true)
                XCTFail("An unresolved command lost its draft")
            } catch { XCTAssertEqual(error as? ClientError, .stale) }

            await client.close()
            let replacement = try await fixture.reopen()
            let reopened = try await OwnerRequest.read(replacement, entry: reviewEntry())
            XCTAssertEqual(reopened.draftScope, evidence.draftScope)
            let retained = try await replacement.draft(for: reopened.draftScope)
            XCTAssertEqual(retained, bytes)
            let pendingDraft = try await replacement.draft(for: unresolved.draftScope)
            XCTAssertEqual(pendingDraft, bytes)
            let pendingCommand = try await replacement.featureCommand(for: unresolved.draftScope)
            XCTAssertEqual(pendingCommand?.id, pending.id)
            await replacement.close()
            XCTAssertEqual(fixture.requests(answersPath).count, 35)
        }
    }

    func testInboxCountUsesReadyRowsAndIgnoresLegacyHumanTickets() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/events":
                reply.stream()
                reply.write(ActivityFrame.ready("owner-inbox") + ActivityFrame.heartbeat)
            case "/v1/workspace":
                let status = URLComponents(string: "?" + (request.query ?? ""))?.queryItems?
                    .first { $0.name == "owner_inbox_status" }?.value ?? ""
                let rows: [[String: Any]] = status == "open"
                    ? [fixtureEntry("request", "request-1"), mediaEntry("ready")]
                    : [fixtureEntry("request", "historic", status: status)]
                OwnerFixture.respond(reply, data: [
                    "workspace_version": 1, "surface": "requests", "needs_you_count": 900,
                    "owner_inbox": ["version": 1, "status": status, "actionable_count": 2,
                                    "rows": rows, "has_more": false, "next_cursor": NSNull()],
                ])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let open = try await OwnerInboxPage.read(fixture.client, status: .open)
            XCTAssertEqual(open.entries.map(\.id.id), ["request-1", "ready"])
            XCTAssertEqual(open.actionableCount, 2)
            for status in [InboxStatus.snoozed, .answered] {
                let page = try await OwnerInboxPage.read(fixture.client, status: status)
                XCTAssertEqual(page.entries.map(\.id.id), ["historic"])
                XCTAssertEqual(page.actionableCount, 2)
            }
            XCTAssertEqual(fixture.requests("/v1/events").count, 1)
        }
        var unready = mediaEntry("unready")
        unready["publication_ready"] = false
        XCTAssertThrowsError(try OwnerInboxPage(wire([
            "version": 1, "status": "open", "actionable_count": 2, "has_more": false,
            "rows": [mediaEntry("ready"), unready],
        ]), status: .open, isFirstPage: true))
        XCTAssertThrowsError(try OwnerInboxPage(wire([
            "version": 1, "status": "open", "actionable_count": 2, "has_more": false, "rows": [mediaEntry("ready")],
        ]), status: .open, isFirstPage: true))
    }

    func testExactReviewAndRequesterDeliveryWithSignedPartialAndNotChecked() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/requests/request-1":
                OwnerFixture.respond(reply, data: requestRow())
            case "/v1/projects/p/review-requests/review-1/context":
                OwnerFixture.respond(reply, data: reviewContext())
            case "/v1/commands/human_request_answer":
                let fields = request.fields
                let answers = fields["answers"] as? [[String: String]] ?? []
                let incomplete = fields["partial"] as? Bool == true || answers.contains { $0["result"] == "not_checked" }
                OwnerFixture.accept(request, using: service, reply, data: [
                    "state": incomplete ? "pending" : "answered", "complete": !incomplete,
                    "response": ["origin": "human_ui", "source_session_id": "human"],
                    "continuation_deliveries": [
                        ["id": "requester-delivery", "recipient_session_id": "requester", "state": "queued"],
                        ["id": "handler-delivery", "recipient_session_id": "implementer", "state": "acknowledged"],
                    ],
                ], allowed: fields["origin"] == nil && fields["actor"] == nil)
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let request = try await OwnerRequest.read(fixture.client, entry: reviewEntry())
            var draft = RequestDraft(text: ["notes": "Observed synthetic evidence"])
            let partial = try request.action(.partial, draft: draft, inspected: [], client: fixture.client)
            fixture.device.permit()
            let partialReceipt = try await partial.send(using: fixture.client, scope: scope)
            guard case .committed(let partialID, let result) = partialReceipt else { return XCTFail("Expected partial receipt") }
            XCTAssertEqual(result["state"].string, "pending")
            XCTAssertEqual(result["response"]["origin"].string, "human_ui")
            let deliveries = OwnerDelivery.rows(result)
            XCTAssertEqual(deliveries.map(\.name), ["requester", "implementer"])
            XCTAssertEqual(deliveries.map(\.title), ["Queued", "Acknowledged"])
            draft.selections["check"] = ["not_checked"]
            XCTAssertThrowsError(try request.action(.answer, draft: draft, inspected: [], client: fixture.client))
            draft.explanation = "Original could not be checked."
            fixture.device.permit()
            let notChecked = try await request.action(.answer, draft: draft, inspected: [], client: fixture.client)
                .send(using: fixture.client, scope: scope)
            guard case .committed(let checkedID, let incomplete) = notChecked else { return XCTFail("Expected recorded reply") }
            XCTAssertNotEqual(partialID, checkedID)
            XCTAssertEqual(incomplete["complete"].bool, false)
            XCTAssertEqual(incomplete["state"].string, "pending")
            draft.selections["check"] = ["passed"]
            XCTAssertThrowsError(try request.action(.answer, draft: draft, inspected: [], client: fixture.client))
            draft.files["support"] = [.init(objectID: "managed-file", objectVersion: 1, sha256: fixtureDigest, name: "Synthetic file")]
            fixture.device.permit()
            let pass = try await request.action(.answer, draft: draft, inspected: Set(request.evidence), client: fixture.client)
                .send(using: fixture.client, scope: scope)
            guard case .committed(_, let complete) = pass else { return XCTFail("Expected recorded verdict") }
            XCTAssertEqual(complete["complete"].bool, true)
            let writes = fixture.requests("/v1/commands/human_request_answer")
            XCTAssertEqual(writes.count, 3)
            XCTAssertEqual(writes.first?.fields["partial"] as? Bool, true)
            XCTAssertNil(writes[1].fields["inspected_evidence"])
            let sent = try XCTUnwrap(writes.last?.fields)
            XCTAssertEqual(sent["form_revision"] as? Int, 7)
            XCTAssertEqual(sent["expected_revision"] as? Int, 11)
            XCTAssertEqual(sent["expected_task_revision"] as? Int, 13)
            XCTAssertEqual(sent["expected_review_request_revision"] as? Int, 2)
            XCTAssertEqual(sent["target_manifest_id"] as? String, "manifest")
            XCTAssertEqual(sent["target_manifest_sha256"] as? String, fixtureDigest)
            XCTAssertEqual(sent["direction_cursor"] as? String, "observed-direction")
            XCTAssertEqual((sent["inspected_evidence"] as? [[String: Any]])?.first?["object_version"] as? Int, 3)
            let files = (sent["files"] as? [[String: Any]])?.first
            XCTAssertEqual((files?["object_refs"] as? [[String: Any]])?.first?["object_id"] as? String, "managed-file")
            XCTAssertNil(files?["paths"])
            XCTAssertNil(sent["origin"])
        }
    }

    func testChangedReviewAfterPresenceDoesNotSendAndOldDraftIsRetained() async throws {
        let verify = Record<Int>()
        let fixture = try OwnerFixture { request, reply, _ in
            if request.path == "/v1/projects/p/requests/request-1" {
                OwnerFixture.respond(reply, data: requestRow())
            } else if request.path == "/v1/projects/p/review-requests/review-1/context" {
                let read = verify.add(1)
                OwnerFixture.respond(reply, data: reviewContext(attachmentVersion: read > 2 ? 4 : 3))
            } else {
                return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let entry = try reviewEntry()
            let old = try await OwnerRequest.read(fixture.client, entry: entry)
            var draft = RequestDraft(text: ["notes": "Retained"], selections: ["check": ["passed"], "choice": ["one"]])
            draft.files["support"] = [.init(objectID: "old-file", objectVersion: 1, sha256: fixtureDigest, name: "Earlier")]
            try await fixture.client.saveDraft(JSONEncoder().encode(draft), target: old.draftScope)
            fixture.device.permit()
            do {
                _ = try await old.action(.answer, draft: draft, inspected: Set(old.evidence), client: fixture.client)
                    .send(using: fixture.client, scope: scope)
                XCTFail("Changed target reached admission")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.requests("/v1/auth/owner/challenges").count, 1)
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
            let revised = try OwnerRequest(entry: entry, request: wire(requestRow(revision: 12, form: 8, target: "new")),
                                           review: wire(reviewContext(target: "new")))
            let reconciled = draft.reconciled(from: old, to: revised)
            XCTAssertNotEqual(old.draftScope, revised.draftScope)
            XCTAssertEqual(reconciled.text, ["notes": "Retained"])
            XCTAssertTrue(reconciled.selections.isEmpty)
            XCTAssertTrue(reconciled.files.isEmpty)
            let bytes = try await fixture.client.draft(for: old.draftScope)
            XCTAssertEqual(try JSONDecoder().decode(RequestDraft.self, from: XCTUnwrap(bytes)), draft)
        }
    }

    func testProofRefusalAndOwnerRuleSwitchUseExistingTransport() async throws {
        let checks = Record<Int>()
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/project-identity/settings":
                OwnerFixture.respond(reply, data: ["id": "project-identity", "revision": 8,
                                                   "policy": ["agent_rule_changes": "owner_only"]])
            case "/v1/commands/project_settings_save":
                let n = checks.add(1)
                if n == 2, service.verifiesCommand(request, projectIDInBody: true) {
                    reply.json(412, OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "", data: [:],
                                                        code: "REVISION_CONFLICT"))
                } else {
                    OwnerFixture.accept(request, using: service, reply, data: ["id": "project-identity"])
                }
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let project = WatchID("project-identity", "project-identity")
            let value = try await client.ownerRead(["v1", "projects", project.id, "settings"], project: project.id)
            do {
                try await AgentRule.allowed.save(client, project: project, observed: value)
                XCTFail("A device signature requires presence")
            } catch { XCTAssertEqual(error as? ClientError, .presenceRequired) }
            XCTAssertTrue(fixture.requests("/v1/commands/project_settings_save").isEmpty)
            fixture.device.permit()
            try await AgentRule.allowed.save(client, project: project, observed: value)
            let checks = fixture.requests("/v1/auth/owner/challenges")
            XCTAssertEqual(checks.last?.fields["payload_sha256"] as? String,
                           "51c5a8c5e2ee72fadfe879b44cb7d7fbf22c2b63a87d58df28c364fa904d0b3c")
            fixture.device.permit()
            do {
                try await AgentRule.allowed.save(client, project: project, observed: value)
                XCTFail("Expected a server revision refusal")
            } catch { XCTAssertEqual(error as? ClientError, .refused(status: 412, code: "REVISION_CONFLICT")) }
            let spoof = try OwnerAction("human_request_answer", project: "p", subject: "request-1",
                                        fields: ["origin": .string("human_ui"), "actor": .string("owner")]) {}
            do {
                _ = try await spoof.send(using: client, scope: scope)
                XCTFail("Caller-supplied provenance was accepted")
            } catch { XCTAssertEqual(error as? ClientError, .invalidRequest) }
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
        }
    }
}
