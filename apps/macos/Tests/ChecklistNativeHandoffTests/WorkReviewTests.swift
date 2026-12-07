import ChecklistOwner
import Foundation
@testable import ChecklistTransport
import XCTest
@testable import ChecklistWorkReview
import ChecklistWatchCore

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

    func testReviewRequestRetryStaysBoundToExactManifestGate() throws {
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
    }

    func testRecoveryAuthenticatesTheExactAttemptWithoutUserSuppliedProof() throws {
        let active = try snapshot(fixtureTask(active: true), attempt: fixtureAttempt(session: "host-session"))
        let target = try XCTUnwrap(active.activeWorkAttempt)
        let operation = WorkReviewCommand.recover(target)
        let fields = try operation.fields(snapshot: active, direction: nil)
        XCTAssertEqual(fields["expected_revision"], .integer(4))
        XCTAssertEqual(fields["expected_attempt_revision"], .integer(2))
        XCTAssertEqual(fields["attempt_id"], .string("attempt"))
        XCTAssertEqual(fields["action"], .string("confirm_stopped_revoke"))
        XCTAssertNil(fields["observation_ref"])
        XCTAssertNil(fields["observation_refs"])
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

}

extension WorkReviewTests {
    @MainActor func testSignedClaimRecoveryUsesOriginalReceiptAndRotatedCredential() async throws {
        let fixture = WorkReviewFixtureState(withholdClaimToken: true)
        try await withOwnerWork(fixture) { transactions, device in
            device.permit()
            let claim = try await transactions.run(.start(policyRevision: 7), snapshot: snapshot())
            guard case .applied("Claim committed. Recover its current credential to continue.") = claim else {
                return XCTFail("Expected the retained original claim")
            }
            let active = try snapshot(fixtureTask(active: true), attempt: fixtureAttempt())
            let target = try XCTUnwrap(active.activeWorkAttempt)
            let stored = try await transactions.originalClaim(on: active)
            let original = try XCTUnwrap(stored)
            XCTAssertEqual(original.command, fixture.claims.values.first)
            let before = try await transactions.credential(on: active)
            XCTAssertNil(before)
            device.permit()
            let recovered = try await transactions.run(.claimRecovery(target, original: original), snapshot: active)
            guard case .applied("Claim credential recovered.") = recovered else { return XCTFail("Expected a rotated credential") }
            let token = try await transactions.credential(on: active)
            let credential = try XCTUnwrap(token)
            XCTAssertEqual(try credential.fields(active)["claim_token"], .string(fixture.rotatedClaim))
            XCTAssertEqual(fixture.recoveries.values.count, 1)
            let changed = try snapshot(fixtureTask(active: true), attempt: fixtureAttempt(revision: 3))
            device.permit()
            do {
                _ = try await transactions.run(.claimRecovery(target, original: original), snapshot: changed)
                XCTFail("Expected a replaced attempt revision to be refused")
            } catch ClientError.stale {}
            XCTAssertEqual(fixture.recoveries.values.count, 1)
        }
    }

    @MainActor func testSignedActiveOwnerPolicyUsesExactAttemptAndReportsMissingCheckpoint() async throws {
        let fixture = WorkReviewFixtureState(policyPending: true)
        try await withOwnerWork(fixture) { transactions, device in
            let selected = try snapshot(fixtureTask(active: true, policy: true), attempt: fixtureAttempt())
            let credential = try XCTUnwrap(WorkCredential(credentialRecord(), ticket: ticket))
            let command = WorkReviewCommand.acknowledge("I reviewed the pending policy", credential: credential)
            device.permit()
            do {
                _ = try await transactions.run(command, snapshot: selected)
                XCTFail("Expected the server to require its recorded checkpoint")
            } catch ClientError.refused(_, "CHECKPOINT_REQUIRED") {}
            fixture.checkpoints.add("recorded-checkpoint")
            device.permit()
            let accepted = try await transactions.run(command, snapshot: selected)
            guard case .applied("Review rules acknowledged.") = accepted else { return XCTFail("Expected the exact policy receipt") }
            XCTAssertEqual(fixture.acknowledgments.values.count, 2)
            let foreign = try snapshot(fixtureTask(active: true, policy: true), attempt: fixtureAttempt(session: "other-session"))
            XCTAssertThrowsError(try command.fields(snapshot: foreign, direction: nil))
        }
    }

    @MainActor func testSignedPriorOwnerReviewReleaseRequiresRetainedAttemptAndCredential() async throws {
        let fixture = WorkReviewFixtureState(priorReview: true)
        try await withOwnerWork(fixture) { transactions, device in
            let selected = try snapshot(fixtureTask(active: true, review: true), attempt: fixtureAttempt(review: true))
            let record = credentialRecord().fields.merging(["phase": .string("review")]) { _, new in new }
            let credential = try XCTUnwrap(WorkCredential(.object(record), ticket: ticket))
            let release = WorkReviewCommand.release(credential, reason: "Return prior review for pickup")
            let foreign = try snapshot(fixtureTask(active: true, review: true),
                                       attempt: fixtureAttempt(session: "other-reviewer", review: true))
            XCTAssertThrowsError(try release.fields(snapshot: foreign, direction: "fixture"))
            device.permit()
            let returned = try await transactions.run(release, snapshot: selected)
            guard case .applied("Claim released.") = returned else { return XCTFail("Expected the signed release receipt") }
            XCTAssertEqual(fixture.releases.values.count, 1)
        }
    }

    @MainActor func testSignedNativeClosureDistinguishesMissingProofAndRetainedRelease() async throws {
        let fixture = WorkReviewFixtureState(nativeClosure: true)
        try await withOwnerWork(fixture) { transactions, device in
            let active = try snapshot(fixtureTask(active: true), attempt: fixtureAttempt(session: "host-session"))
            device.permit()
            let unproved = try await transactions.run(.recover(try XCTUnwrap(active.activeWorkAttempt)), snapshot: active)
            guard case .observed("Closure is unknown. The host has not proved that both the process and registry entry are gone.") = unproved
            else { return XCTFail("Expected the exact missing capability") }
            fixture.hostPending.add(true)
            device.permit()
            let pending = try await transactions.run(.recover(try XCTUnwrap(active.activeWorkAttempt)), snapshot: active)
            guard case .observed("The host proved closure. Release is waiting on source executions.") = pending
            else { return XCTFail("Expected the recorded closure blocker") }
            fixture.hostReleased.add(true)
            let retained = try snapshot(fixtureTask(active: false), attempt: fixtureAttempt(session: "host-session", released: true))
            let released = try XCTUnwrap(retained.workAttempt("attempt".opaqueID))
            device.permit()
            let proved = try await transactions.run(.recover(released), snapshot: retained)
            guard case .applied("The host released this claim. Closure receipt: fixture-observation") = proved
            else { return XCTFail("Expected the exact retained closure") }
            XCTAssertEqual(fixture.closureReads.values.count, 3)
        }
    }

    @MainActor func testLegacyWorkHealthAndClosureStayQuietWithoutRetry() async throws {
        let fixture = WorkReviewFixtureState(nativeClosure: true)
        try await withOwnerWork(fixture) { transactions, device in
            fixture.closureUnavailable.add(true)
            let selected = try snapshot(fixtureTask(active: true), attempt: fixtureAttempt(session: "host-session"))
            let command = WorkReviewCommand.recover(try XCTUnwrap(selected.activeWorkAttempt))
            let state = WorkReviewState()
            device.permit()
            await state.run(command, using: selected, transactions: transactions) { XCTFail("No closure was recorded") }
            XCTAssertTrue(state.unavailable.contains("work_recover"))
            XCTAssertNil(state.message)
            XCTAssertNil(state.pending)
            XCTAssertEqual(fixture.closureReads.values.count, 1)
            try await checkMissingHealth(using: transactions.read.client, fixture: fixture)
        }
    }

    @MainActor private func checkMissingHealth(using client: ChecklistClient, fixture: WorkReviewFixtureState) async throws {
        var navigation = WatchNavigation()
        navigation.open(.ticket(ticket), source: .search)
        navigation.setPanel(.evidence)
        let entry = try XCTUnwrap(navigation.current)
        for code in [404, 501, 403] {
            fixture.healthStatuses.add(code)
            let detail = try await WatchDetail.read(client, entry: entry, cursor: nil, generation: nil)
            XCTAssertNil(detail.sections["Work health"])
            XCTAssertEqual(detail.issues["Work health"], code == 403 ? .denied : nil)
        }
        XCTAssertEqual(fixture.healthReads.values, [404, 501, 403])
    }

    @MainActor private func withOwnerWork(
        _ fixtureState: WorkReviewFixtureState,
        execute: (WorkReviewTransactions, SoftwareDevice) async throws -> Void
    ) async throws {
        let fixture = try LoopbackHTTPS()
        defer { fixture.close() }
        let software = SoftwareDevice()
        let service = ScriptedService(origin: fixture.directOrigin, fingerprint: software.fingerprint)
        let client = fixture.client(storage: MemoryVault(), device: software)
        service.install(on: fixture) { request, reply in
            fixtureState.respond(request, reply: reply, service: service)
        }
        let stream = try await start(client, device: software, service: service)
        defer { stream.cancel() }
        try await execute(.init(read: .init(client: client, ticket: ticket)), software)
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

    private func snapshot(_ task: [String: Any], attempt: [String: Any]) throws -> WorkReviewSnapshot {
        .init(ticket: ticket, task: try watchValue(task),
              context: try watchValue(["collections": ["attempts": [attempt]]]), health: .null)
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
    let recoveries = Record<String>()
    let acknowledgments = Record<String>()
    let releases = Record<String>()
    let closureReads = Record<String>()
    let hostReleased = Record<Bool>()
    let hostPending = Record<Bool>()
    let healthStatuses = Record<Int>()
    let healthReads = Record<Int>()
    let closureUnavailable = Record<Bool>()
    let rotatedClaim = String(repeating: "b", count: 64)
    private let withholdClaimToken: Bool
    private let policyPending: Bool
    private let priorReview: Bool
    private let nativeClosure: Bool
    private let syntheticClaim = String(repeating: "0", count: 64)

    init(withholdClaimToken: Bool = false, policyPending: Bool = false, priorReview: Bool = false, nativeClosure: Bool = false) {
        self.withholdClaimToken = withholdClaimToken
        self.policyPending = policyPending
        self.priorReview = priorReview
        self.nativeClosure = nativeClosure
    }

    func respond(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects/tools/policy"):
            reply.json(["data": ["revision": 7, "policy": [:]]])
        case ("GET", "/v1/projects/tools/tickets/selected-ticket"):
            reply.json(["data": task()])
        case ("GET", "/v1/projects/tools/tickets/selected-ticket/context"):
            let attempt = fixtureAttempt(session: nativeClosure ? "host-session" : nil, review: priorReview,
                                         released: !hostReleased.values.isEmpty)
            reply.json(["data": ["task": task(), "project_id": "tools", "direction_cursor": "confirmed-context",
                                 "collections": ["attempts": [attempt]]]])
        case ("GET", "/v1/projects/tools/tickets/selected-ticket/health"):
            let status = healthStatuses.values.last ?? 503
            healthReads.add(status)
            reply.send(status)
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
        case ("GET", let path) where closureUnavailable.values.last == true &&
            path == closureReads.values.last.map({ "/v1/commands/" + $0 }):
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
        default:
            return respondAuthority(request, reply: reply, service: service)
        }
        return true
    }

    private func respondAuthority(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply,
                                  service: ScriptedService) -> Bool {
        guard request.method == "POST" else { return false }
        switch request.path {
        case "/v1/commands/work_claim_recover": recoverClaim(request, reply: reply, service: service)
        case "/v1/commands/policy_acknowledge": acknowledge(request, reply: reply, service: service)
        case "/v1/commands/work_release": release(request, reply: reply, service: service)
        case "/v1/commands/work_recover": closure(request, reply: reply, service: service)
        default: return false
        }
        return true
    }

    private func task() -> [String: Any] {
        let active = policyPending || priorReview || !claims.values.isEmpty || (nativeClosure && hostReleased.values.isEmpty)
        return fixtureTask(active: active, policy: policyPending, review: priorReview)
    }

    private func claim(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true),
              request.fields["project_id"] as? String == "tools", request.fields["task_id"] as? String == "selected-ticket",
              request.fields["phase"] as? String == "implementation" else { reply.send(403); return }
        claims.add(id)
        var result: [String: Any] = [
            "id": "attempt", "task_id": "selected-ticket", "project_id": "tools", "phase": "implementation",
            "state": "active", "task": task(), "policy_snapshot": [:],
        ]
        if !withholdClaimToken { result["claim_token"] = syntheticClaim }
        succeeded(id, result, reply)
    }

    private func checkpoint(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true),
              request.fields["attempt_id"] as? String == "attempt", request.fields["direction_cursor"] as? String == "confirmed-context",
              request.fields["claim_token"] as? String == syntheticClaim else { reply.send(403); return }
        checkpoints.add(id)
        reply.send(503)
    }

    private func recoverClaim(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = signedAttempt(request, using: service),
              request.fields["expected_revision"] as? Int == 4,
              request.fields["expected_attempt_revision"] as? Int == 2,
              request.fields["original_command_id"] as? String == claims.values.first
        else { reply.send(403); return }
        recoveries.add(id)
        succeeded(id, ["id": "attempt", "project_id": "tools", "task_id": "selected-ticket", "revision": 2,
                       "state": "active", "claim_token": rotatedClaim], reply)
    }

    private func acknowledge(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = signedAttempt(request, using: service), request.fields["claim_token"] as? String == syntheticClaim,
              request.fields["expected_revision"] as? Int == 4, request.fields["expected_attempt_revision"] as? Int == 2,
              request.fields["policy_revision"] as? Int == 8 else { reply.send(403); return }
        acknowledgments.add(id)
        if checkpoints.values.isEmpty {
            refused(id, code: "CHECKPOINT_REQUIRED", details: [:], reply: reply)
        } else {
            let attempt = fixtureAttempt().merging(["policy_revision": 8]) { _, new in new }
            succeeded(id, ["task": fixtureTask(active: true), "attempt": attempt], reply)
        }
    }

    private func release(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        guard let id = signedAttempt(request, using: service), request.fields["claim_token"] as? String == syntheticClaim,
              request.fields["continuation"] as? String == "review",
              request.fields["direction_cursor"] as? String == "confirmed-context" else { reply.send(403); return }
        releases.add(id)
        succeeded(id, fixtureTask(active: false, review: true), reply)
    }

    private func closure(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        let released = !hostReleased.values.isEmpty
        guard let id = signedAttempt(request, using: service), request.fields["expected_attempt_revision"] as? Int == 2,
              request.fields["expected_revision"] as? Int == (released ? 3 : 4),
              request.fields["action"] as? String == "confirm_stopped_revoke",
              request.fields["observation_ref"] == nil, request.fields["observation_refs"] == nil
        else { reply.send(403); return }
        closureReads.add(id)
        if closureUnavailable.values.last == true {
            reply.send(501)
        } else if released {
            succeeded(id, ["attempt_id": "attempt", "state": "released", "observation_ref": "fixture-observation", "task": task()], reply)
        } else if hostPending.values.last == true {
            refused(id, code: "NATIVE_CLOSURE_PENDING", details: ["attempt_id": "attempt", "state": "release_pending",
                    "observation_ref": "fixture-observation", "blocked_on": "source_executions"], reply: reply)
        } else {
            refused(id, code: "NATIVE_CLOSURE_UNPROVEN",
                    details: ["attempt_id": "attempt", "state": "unknown", "missing_capability": "host_process_and_registry_closure"],
                    reply: reply)
        }
    }

    private func signedAttempt(_ request: LoopbackHTTPS.Request, using service: ScriptedService) -> String? {
        guard service.verifiesCommand(request, projectIDInBody: true), request.fields["project_id"] as? String == "tools",
              request.fields["task_id"] as? String == "selected-ticket", request.fields["attempt_id"] as? String == "attempt"
        else { return nil }
        return request.headers["checklist-command-id"]
    }

    private func succeeded(_ id: String, _ data: [String: Any], _ reply: LoopbackHTTPS.Reply) {
        reply.json(["command_id": id, "command_outcome": "succeeded", "data": data], headers: ["Cache-Control": "no-store"])
    }

    private func refused(_ id: String, code: String, details: [String: String], reply: LoopbackHTTPS.Reply) {
        reply.json(409, ["command_id": id, "command_outcome": "rejected", "error": ["code": code, "details": details]],
                   headers: ["Cache-Control": "no-store"])
    }
}

private func fixtureTask(active: Bool, policy: Bool = false, review: Bool = false) -> [String: Any] {
    var data: [String: Any] = [
        "id": "selected-ticket", "project_id": "tools", "status_category": review ? "review" : "queued",
        "readiness": "ready", "kind": "question", "key": "TOOLS-1", "title": "Work fixture",
        "planned_assignee": "human", "revision": active ? 4 : 3,
    ]
    if active { data["active_attempt_id"] = "attempt" }
    if policy { data["pending_policy_revision"] = 8 }
    if review { data["current_manifest_id"] = "published" }
    return data
}

private func fixtureAttempt(session: String? = nil, revision: Int = 2, review: Bool = false,
                            released: Bool = false) -> [String: Any] {
    var row: [String: Any] = [
        "id": "attempt", "project_id": "tools", "task_id": "selected-ticket",
        "state": released ? "released" : "active", "phase": review ? "review" : "implementation", "revision": revision,
    ]
    row["session_id"] = session
    if review {
        row["review_request_id"] = "prior-review-request"
        row["manifest_id"] = "published"
        row["gate"] = "review"
    }
    return row
}

private func watchValue(_ json: [String: Any]) throws -> WatchValue {
    try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: json))
}
