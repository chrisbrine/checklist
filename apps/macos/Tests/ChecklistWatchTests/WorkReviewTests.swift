import ChecklistOwner
@testable import ChecklistTransport
import XCTest
@testable import ChecklistWorkReview

final class WorkReviewTests: XCTestCase {
    private let ticket = WatchID("tools", "selected-ticket")

    func testStartBindsTheReadyOwnerTicketAndCurrentPolicy() throws {
        let operation = WorkReviewCommand.start(policyRevision: 7)
        let ready = snapshot()
        XCTAssertTrue(ready.canStart)
        XCTAssertEqual(try operation.fields(snapshot: ready, direction: nil), [
            "task_id": .string(ticket.id), "expected_revision": .integer(3),
            "phase": .string("implementation"), "policy_revision": .integer(7),
        ])
        let blocked = snapshot(["prerequisite_blockers": .array([.object(["required": .boolean(true)])])])
        XCTAssertThrowsError(try operation.fields(snapshot: blocked, direction: nil))
        XCTAssertTrue(snapshot(["planned_assignee": .null]).canStart)
        let alreadySubmitted = snapshot(["planned_assignee": .null, "current_manifest_id": .string("submitted")])
        XCTAssertThrowsError(try operation.fields(snapshot: alreadySubmitted, direction: nil))
        XCTAssertThrowsError(try operation.fields(snapshot: snapshot(["id": .string("another")]), direction: nil))
    }

    func testProjectPolicyAckDoesNotSendOwnerClaimFields() throws {
        let awaiting = snapshot(["pending_policy_revision": .integer(8)])
        let operation = WorkReviewCommand.acknowledge("Review rules checked")
        XCTAssertEqual(try operation.fields(snapshot: awaiting, direction: nil), [
            "task_id": .string(ticket.id), "expected_revision": .integer(3),
            "reason": .string("Review rules checked"),
        ])
        let ongoing = snapshot(["active_attempt_id": .string("attempt"), "pending_policy_revision": .integer(8)])
        XCTAssertThrowsError(try operation.fields(snapshot: ongoing, direction: nil))
    }

    func testClaimScopeAndSubmissionEvidenceBindTheExactAttemptAndAcceptance() throws {
        let credential = try XCTUnwrap(WorkCredential(credentialRecord(), ticket: ticket))
        XCTAssertNil(WorkCredential(credentialRecord(), ticket: WatchID(ticket.project, "different-ticket")))
        let active = snapshot(["active_attempt_id": .string(credential.attempt), "acceptance_revision": .integer(9)])
        let artifact = try XCTUnwrap(WorkArtifact(artifactRecord(), for: ticket))
        let request = WorkReviewCommand.evidence(credential, .files([artifact]))
        let arguments = try request.fields(snapshot: active, direction: "direction-fixture")
        XCTAssertEqual(arguments["attempt_id"], .string(credential.attempt))
        XCTAssertEqual(arguments["acceptance_revision"], .integer(9))
        XCTAssertEqual(arguments["evidence_manifest"]?["artifact_refs"].array, [artifact.reference])
        XCTAssertThrowsError(try request.fields(snapshot: active, direction: nil))
        XCTAssertThrowsError(try request.fields(snapshot: snapshot(["active_attempt_id": .string("replacement")]), direction: "old"))
    }

    func testManagedEvidenceMustBelongToTicketAndBeAvailable() {
        XCTAssertNotNil(WorkArtifact(artifactRecord(), for: ticket))
        XCTAssertNil(WorkArtifact(artifactRecord(["task_id": .string("other")]), for: ticket))
        XCTAssertNil(WorkArtifact(artifactRecord(["project_id": .string("another")]), for: ticket))
        XCTAssertNil(WorkArtifact(artifactRecord(["availability": .string("cleaned")]), for: ticket))
        XCTAssertNil(WorkArtifact(artifactRecord(["mode": .string("reference")]), for: ticket))
        XCTAssertNil(WorkArtifact(artifactRecord(["sha256": .string("missing-digest")]), for: ticket))
    }

    func testReviewRequestRetryAndCopyStayBoundToExactManifestGate() throws {
        let request = try XCTUnwrap(WorkReviewRequest(reviewRecord(), ticket: ticket, manifest: "submission"))
        let draft = ReviewRequestDraft(manifest: "submission", gate: "review", prior: request,
                                       reason: "Additional evidence", reviewer: "reviewer", supplemental: [])
        let operation = WorkReviewCommand.review(draft)
        let active = snapshot(["current_manifest_id": .string("submission")])
        let arguments = try operation.fields(snapshot: active, direction: nil)
        XCTAssertEqual(arguments["supersedes_request_id"], .string("request"))
        XCTAssertEqual(arguments["reviewer_session_id"], .string("reviewer"))
        XCTAssertThrowsError(try operation.fields(snapshot: snapshot(["current_manifest_id": .string("new")]), direction: nil))
        XCTAssertNil(WorkReviewRequest(reviewRecord(), ticket: ticket, manifest: "another"))
        let copy = try workReviewInstruction(request, ticket: ticket, title: "TOOLS-11")
        XCTAssertTrue(copy.contains("\"target_manifest_id\" : \"submission\""))
        XCTAssertTrue(copy.contains("\"review_request_id\" : \"request\""))
    }

    func testRecoveryRequiresSeparateProcessRegistryAndFileObservations() throws {
        let active = snapshot(["active_attempt_id": .string("attempt")])
        let observation = RecoveryObservation(attempt: "attempt", reason: "Work stopped",
                                              process: "Checked actual host process", registry: "Checked actual registry",
                                              files: "Checked the reserved files", executions: [])
        let operation = WorkReviewCommand.recover(observation)
        let fields = try operation.fields(snapshot: active, direction: nil)
        XCTAssertEqual(fields["observation_refs"], .array([.string(observation.process), .string(observation.registry)]))
        XCTAssertEqual(fields["file_state_refs"], .array([.string(observation.files)]))
        let missing = RecoveryObservation(attempt: "attempt", reason: "Work stopped", process: "Checked process",
                                          registry: " ", files: "Checked files", executions: [])
        XCTAssertThrowsError(try WorkReviewCommand.recover(missing).fields(snapshot: active, direction: nil))
        XCTAssertThrowsError(try operation.fields(snapshot: snapshot(), direction: nil))
    }

    func testFindingWaiverAndCompletionUseDistinctRevisionBases() throws {
        let current = snapshot(["current_manifest_id": .string("submitted")])
        let record: WatchValue = .object([
            "id": .string("finding"), "task_id": .string(ticket.id), "revision": .integer(12), "state": .string("open"),
        ])
        let waiver = WorkReviewCommand.waive(.init(finding: record, reason: "Owner reviewed the exception"))
        XCTAssertEqual(try waiver.fields(snapshot: current, direction: nil), [
            "finding_id": .string("finding"), "expected_revision": .integer(12),
            "reason": .string("Owner reviewed the exception"),
        ])
        let foreign = WorkReviewCommand.waive(.init(
            finding: .object(record.fields.merging(["task_id": .string("foreign")]) { _, new in new }),
            reason: "Owner reviewed the exception"
        ))
        XCTAssertThrowsError(try foreign.fields(snapshot: current, direction: nil))
        let finish = WorkReviewCommand.complete(accepted: ["passed-verdict"])
        XCTAssertEqual(try finish.fields(snapshot: current, direction: "scope"), [
            "task_id": .string(ticket.id), "expected_revision": .integer(3), "current_manifest_id": .string("submitted"),
            "accepted_verdict_ids": .array([.string("passed-verdict")]), "direction_cursor": .string("scope"),
        ])
        XCTAssertThrowsError(try finish.fields(snapshot: snapshot(), direction: "scope"))
    }

    func testSubmissionHistoryDoesNotReuseReviewIDsFromAnotherManifest() throws {
        var timeline = WorkReviewTimeline()
        let first = event("first", manifest: "older", request: "request-earlier")
        let second = event("second", manifest: "newer", request: "request-current")
        timeline.receive(try WorkReviewPage(.object(["events": .array([first]), "next_cursor": .string("more")]), key: "events"),
                         more: false)
        timeline.receive(try WorkReviewPage(.object(["events": .array([first, second]), "has_more": .boolean(false)]), key: "events"),
                         more: true)
        XCTAssertEqual(timeline.manifests(current: "newer", recorded: []).map(\.rawValue), ["newer", "older"])
        XCTAssertEqual(timeline.reviewIDs(for: "newer").map(\.rawValue), ["request-current"])
        XCTAssertEqual(timeline.events.count, 2)
    }

    @MainActor func testSignedOwnerClaimAndCheckpointRecoverWithoutResubmission() async throws {
        let fixture = try LoopbackHTTPS()
        defer { fixture.close() }
        let software = SoftwareDevice()
        let service = ScriptedService(origin: fixture.directOrigin, fingerprint: software.fingerprint)
        let vault = MemoryVault()
        let client = fixture.client(storage: vault, device: software)
        let serverState = WorkReviewFixtureState()
        service.install(on: fixture) { request, reply in
            serverState.respond(request, reply: reply, service: service)
        }
        let stream = try await start(client, device: software, service: service)
        defer { stream.cancel() }

        let transactions = WorkReviewTransactions(read: .init(client: client, ticket: ticket))
        software.permit()
        let start = try await transactions.run(.start(policyRevision: 7), snapshot: snapshot())
        guard case .applied("Your work started.") = start else { return XCTFail("Expected a committed claim") }

        let active = snapshot(["active_attempt_id": .string("attempt"), "revision": .integer(4)])
        let saved = try await transactions.credential(on: active)
        let credential = try XCTUnwrap(saved)
        try await transactions.saveDecision("Retain this unsent decision", for: credential)
        let draft = try await transactions.decisionDraft(for: credential)
        XCTAssertEqual(draft, "Retain this unsent decision")
        software.permit()
        let check = try await transactions.run(.checkpoint(credential, progress: "Finished verifying fixture files"),
                                               snapshot: active)
        guard case .pending(let attempt) = check else { return XCTFail("Expected the lost checkpoint response") }
        XCTAssertEqual(attempt.method, "work_checkpoint")

        let resumed = try await transactions.recover(attempt)
        guard case .applied("Checkpoint recorded.") = resumed else { return XCTFail("Expected the original receipt") }
        XCTAssertEqual(serverState.checkpoints.values.count, 1)
        let outstanding = try await transactions.pending()
        XCTAssertNil(outstanding)
        await client.close()
    }

    @MainActor private func start(_ client: ChecklistClient, device: SoftwareDevice, service: ScriptedService)
        async throws -> Task<Void, any Error> {
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let phases = Record<StreamStatus>()
        let task = Task {
            try await client.watch(apply: { _, _, _ in }, status: { _ = phases.add($0) })
        }
        let timeout = ContinuousClock.now + .seconds(5)
        while !phases.values.contains(.current), ContinuousClock.now < timeout {
            try await Task.sleep(for: .milliseconds(20))
        }
        guard phases.values.contains(.current) else {
            task.cancel()
            throw ClientError.offline
        }
        return task
    }

    private func snapshot(_ extra: [String: WatchValue] = [:]) -> WorkReviewSnapshot {
        let base: [String: WatchValue] = [
            "id": .string(ticket.id), "project_id": .string(ticket.project), "revision": .integer(3),
            "kind": .string("question"), "status_category": .string("queued"), "readiness": .string("ready"),
            "planned_assignee": .object(["kind": .string("human")]),
        ]
        return .init(ticket: ticket, task: .object(base.merging(extra) { _, new in new }), context: .null, health: .null)
    }

    private func credentialRecord() -> WatchValue {
        .object(["id": .string("attempt"), "task_id": .string(ticket.id), "project_id": .string(ticket.project),
                 "state": .string("active"), "phase": .string("implementation"),
                 "claim_token": .string(String(repeating: "0", count: 64))])
    }

    private func artifactRecord(_ extra: [String: WatchValue] = [:]) -> WatchValue {
        let fields: [String: WatchValue] = [
            "id": .string("attachment"), "task_id": .string(ticket.id), "project_id": .string(ticket.project),
            "mode": .string("managed"), "availability": .string("available"), "revision": .integer(2),
            "sha256": .string(String(repeating: "a", count: 64)),
        ]
        return .object(fields.merging(extra) { _, new in new })
    }

    private func reviewRecord() -> WatchValue {
        .object(["id": .string("request"), "task_id": .string(ticket.id), "project_id": .string(ticket.project),
                 "gate": .string("review"), "revision": .integer(4), "state": .string("blocked"),
                 "manifest_id": .string("submission")])
    }

    private func event(_ id: String, manifest: String, request: String) -> WatchValue {
        .object(["id": .string(id), "kind": .string("work_submitted"),
                 "data": .object(["manifest_id": .string(manifest), "review_request_ids": .array([.string(request)])])])
    }
}

private struct WorkReviewFixtureState: Sendable {
    let claims = Record<String>()
    let checkpoints = Record<String>()
    private let syntheticClaim = String(repeating: "0", count: 64)

    func respond(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects/tools/policy"):
            reply.json(["data": ["revision": 7, "policy": [:]]])
        case ("GET", "/v1/projects/tools/tickets/selected-ticket"):
            reply.json(["data": task()])
        case ("GET", "/v1/projects/tools/tickets/selected-ticket/context"):
            reply.json(["data": ["task": task(), "project_id": "tools", "direction_cursor": "confirmed-context"]])
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": UUID().uuidString.lowercased(), "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/work_claim"):
            claim(request, reply: reply, service: service)
        case ("POST", "/v1/commands/work_checkpoint"):
            checkpoint(request, reply: reply, service: service)
        case ("GET", let path) where path == checkpoints.values.last.map({ "/v1/commands/" + $0 }):
            let id = String(path.split(separator: "/").last ?? "")
            reply.json(["command_id": id, "command_outcome": "committed", "data": ["checkpoint_id": "checkpoint-1"]])
        default:
            return false
        }
        return true
    }

    private func task() -> [String: Any] {
        var data: [String: Any] = [
            "id": "selected-ticket", "project_id": "tools", "status_category": "queued", "readiness": "ready",
            "planned_assignee": "human", "revision": 3,
        ]
        if !claims.values.isEmpty { data["active_attempt_id"] = "attempt"; data["revision"] = 4 }
        return data
    }

    private func claim(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true),
              request.fields["project_id"] as? String == "tools", request.fields["task_id"] as? String == "selected-ticket",
              request.fields["phase"] as? String == "implementation" else { reply.send(403); return }
        claims.add(id)
        reply.json(["command_id": id, "command_outcome": "succeeded", "data": [
            "id": "attempt", "task_id": "selected-ticket", "project_id": "tools", "phase": "implementation",
            "state": "active", "claim_token": syntheticClaim,
        ]], headers: ["Cache-Control": "no-store"])
    }

    private func checkpoint(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true),
              request.fields["attempt_id"] as? String == "attempt", request.fields["direction_cursor"] as? String == "confirmed-context",
              request.fields["claim_token"] as? String == syntheticClaim else { reply.send(403); return }
        checkpoints.add(id)
        reply.send(503)
    }
}
