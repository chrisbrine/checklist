import ChecklistTestFixtures
import ChecklistOwner
import ChecklistTransport
@testable import ChecklistWorkReview
import Foundation
import XCTest

@MainActor
final class WorkReviewPreparationTests: XCTestCase {
    func testPreparesExactReviewThroughBearerProjectionAndUsesServiceInstruction() async throws {
        let target = ReviewPreparationFixture()
        let packet = try target.packet()
        let selections = Record<Bool>()
        let fixture = try WatchFixture { request, reply, _ in
            if request.path == target.contextPath {
                selections.add(request.method == "GET" && WatchFixture.args(request) == target.selectors)
                target.reply(packet, to: reply)
                return true
            }
            guard request.path == target.route else { return false }
            selections.add(target.matches(request))
            target.reply(packet, to: reply)
            return true
        }
        defer { fixture.server.close() }
        let read = try await target.connect(fixture)
        let request = try target.request()
        let providers = try await read.preparationProviders(for: request)
        XCTAssertEqual(providers, ["claude"])
        let scope = try await fixture.client.currentProjectScope(target.ticket.project)
        let result = try await read.prepareReview(request, provider: "claude", scope: scope)
        XCTAssertEqual(result?.provider, "claude")
        XCTAssertEqual(result?.instruction, target.instruction)
        XCTAssertEqual(selections.values, [true, true])
    }

    func testUnavailableRouteIsEmptyWithoutResubmittingOrCopyInstruction() async throws {
        for status in [404, 501] {
            let target = ReviewPreparationFixture()
            let fixture = try WatchFixture { request, reply, _ in
                guard request.path == target.route else { return false }
                reply.json(status, ["error": ["code": status == 404 ? "NOT_FOUND" : "NOT_IMPLEMENTED"]])
                return true
            }
            defer { fixture.server.close() }
            let read = try await target.connect(fixture)
            let scope = try await fixture.client.currentProjectScope(target.ticket.project)
            let result = try await read.prepareReview(target.request(), provider: "claude", scope: scope)
            XCTAssertNil(result, "HTTP \(status)")
            XCTAssertEqual(fixture.server.requests.filter { $0.path == target.route }.count, 1)
        }
    }

    func testRetainsAuthorityRefusalAndRejectsChangedTargetsAndClaimedLaunch() async throws {
        let target = ReviewPreparationFixture()
        let tested = Record<Bool>()
        let variants = try [
            target.packet(["claim_acquired": .boolean(true)]),
            target.packet(["task": .object(["id": .string(target.ticket.id), "project_id": .string(target.ticket.project),
                                            "current_manifest_id": .string("replacement")])]),
            target.packet(["review_request": .object(target.requestFields.merging(["revision": .integer(7)]) { _, new in new })]),
            target.packet(["review_contract": .object(["task_id": .string(target.ticket.id), "manifest_id": .string("submission"),
                                                        "sha256": .string(String(repeating: "f", count: 64))])]),
        ]
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == target.route else { return false }
            let index = tested.add(target.matches(request))
            if let data = variants.dropFirst(index - 1).first {
                target.reply(data, to: reply)
            } else {
                reply.json(409, ["error": ["code": "POLICY_DENIED"]])
            }
            return true
        }
        defer { fixture.server.close() }
        let read = try await target.connect(fixture)
        let request = try target.request()
        let scope = try await fixture.client.currentProjectScope(target.ticket.project)
        let errors: [ClientError] = [.invalidResponse, .stale, .stale, .integrity, .refused(status: 409, code: "POLICY_DENIED")]
        for expected in errors {
            do {
                _ = try await read.prepareReview(request, provider: "claude", scope: scope)
                XCTFail("Expected \(expected)")
            } catch let error as ClientError { XCTAssertEqual(error, expected) }
        }
        XCTAssertEqual(tested.values, Array(repeating: true, count: errors.count))
    }
}

private struct ReviewPreparationFixture: Sendable {
    let ticket = WatchID("p", "reviewed")
    let route = "/v1/commands/review_prepare"
    let instruction = "Fresh enrolled Claude reviewer for request req, submission submission, and gate review."
    var contextPath: String { "/v1/projects/p/review-requests/req/context" }
    var selectors: [String: String] { ["task_id": ticket.id, "target_manifest_id": "submission", "gate": "review"] }

    var requestFields: [String: WatchValue] {
        ["id": .string("req"), "task_id": .string(ticket.id), "project_id": .string(ticket.project),
         "manifest_id": .string("submission"), "state": .string("queued"), "gate": .string("review"), "revision": .integer(4)]
    }

    func request() throws -> WorkReviewRequest {
        try XCTUnwrap(WorkReviewRequest(.object(requestFields), ticket: ticket, manifest: "submission"))
    }

    @MainActor func connect(_ fixture: WatchFixture) async throws -> WorkReviewRead {
        _ = try await fixture.client.probe()
        fixture.device.permit()
        try await fixture.client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                                      confirmedServerID: fixture.service.serverID)
        return WorkReviewRead(client: fixture.client, ticket: ticket)
    }

    func packet(_ changes: [String: WatchValue] = [:]) throws -> [String: WatchValue] {
        let roles: WatchValue = .object(["reviewer": .object(["providers": .array([.string("claude")])])])
        let policy: WatchValue = .object(["allowed_providers": .array([.string("codex"), .string("claude")]), "roles": roles])
        var contract: [String: WatchValue] = ["task_id": .string(ticket.id), "manifest_id": .string("submission"),
                                             "review_policy": policy]
        let canonical = try CanonicalJSON.encode(JSONEncoder().encode(contract))
        contract["sha256"] = .string(canonical.ownerDigest)
        let base: [String: WatchValue] = [
            "task": .object(["id": .string(ticket.id), "project_id": .string(ticket.project),
                             "current_manifest_id": .string("submission")]),
            "target_manifest": .object(["id": .string("submission")]), "review_request": .object(requestFields),
            "review_contract": .object(contract), "provider": .string("claude"), "mode": .string("copy_instruction"),
            "instruction": .string(instruction), "launch_available": .boolean(false),
            "session_connected": .boolean(false), "claim_acquired": .boolean(false),
        ]
        return base.merging(changes) { _, new in new }
    }

    func matches(_ request: LoopbackHTTPS.Request) -> Bool {
        guard request.method == "POST", request.query == nil, request.headers["content-type"] == "application/json",
              request.headers["authorization"]?.hasPrefix("Bearer ") == true,
              request.headers["checklist-command-id"] == nil else { return false }
        var fields = request.fields
        let revision = fields.removeValue(forKey: "expected_revision") as? Int
        let expected = selectors.merging(["project_id": ticket.project, "review_request_id": "req", "provider": "claude"]) {
            _, selected in selected
        }
        return revision == 4 && (fields as? [String: String]) == expected
    }

    func reply(_ packet: [String: WatchValue], to reply: LoopbackHTTPS.Reply) {
        reply.json(["data": WatchFixture.dictionary(packet)], headers: ["Cache-Control": "no-store"])
    }
}
