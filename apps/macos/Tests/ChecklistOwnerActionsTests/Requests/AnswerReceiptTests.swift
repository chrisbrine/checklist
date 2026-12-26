import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class AnswerReceiptTests: XCTestCase {
    private let target = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)
    private let answer = "/v1/commands/human_request_answer"

    private func service(_ modes: Record<String>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            let mode = modes.values.last ?? "initial"
            if request.path == "/v1/projects/p/requests/request-1" {
                OwnerFixture.respond(reply, data: requestRow(form: mode == "changed" ? 8 : 7, withReview: false))
            } else if request.path == "/v1/commands/human_request_answer" {
                guard service.verifiesCommand(request, projectIDInBody: true) else { return false }
                reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]])
            } else if request.path.hasPrefix("/v1/commands/"), request.method == "GET" {
                Self.status(mode, request.path, reply)
            } else { return false }
            return true
        }
    }

    private nonisolated static func status(_ mode: String, _ path: String, _ reply: LoopbackHTTPS.Reply) {
        let id = String(path.split(separator: "/").last ?? "")
        let headers = ["Cache-Control": "no-store"]
        switch mode {
        case "foreign": reply.json(404, ["error": ["code": "NOT_FOUND"]])
        case "missing": reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
        case "expired": reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]])
        case "offline": reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]])
        default:
            let data = ["id": "request-1", "state": "pending"]
            reply.json(OwnerFixture.receipt(id, data: data), headers: headers)
        }
    }

    private func lose(_ fixture: OwnerFixture) async throws -> (RequestDesk, String) {
        let desk = RequestDesk.of(fixture.client, target)
        try await desk.open()
        _ = desk.edit("notes", .string("first"), from: NativeDraftSource().next(), seen: 0)
        try await desk.flush()
        let plan = try desk.plan(.partial)
        fixture.device.permit()
        _ = try await desk.send(plan, permit: desk.reserve(plan))
        guard case .pending(let id) = desk.result else { throw WatchIssue.changed }
        XCTAssertEqual(fixture.requests(answer).count, 1)
        XCTAssertThrowsError(try desk.plan(.partial))
        return (desk, id)
    }

    func testRestartAndLateSuccessResolveOnlyOriginalIDAndKeepNewText() async throws {
        let modes = Record<String>()
        let fixture = try service(modes)
        try await fixture.withSession { _ in
            let (desk, id) = try await lose(fixture)
            _ = desk.edit("notes", .string("later"), from: NativeDraftSource().next(), seen: 1)
            try await desk.flush()
            await fixture.client.close()
            let client = try await fixture.reopen()
            let reopened = RequestDesk.of(client, target)
            try await reopened.open()
            XCTAssertEqual(reopened.result, .pending(id))
            let form = try XCTUnwrap(reopened.request)
            _ = try await reopened.recover(id, for: form)
            XCTAssertEqual(reopened.draft.text["notes".opaqueID], "later")
            XCTAssertEqual(fixture.requests("/v1/commands/" + id).map(\.method), ["GET"])
            XCTAssertEqual(fixture.requests(answer).count, 1)
            let retired = try await client.featureCommand(for: form.draftScope)
            XCTAssertNil(retired)
            await client.close()
        }
    }

    func testPassiveLookupsCannotResendOrEnableRetryWithoutAuthoritativeAbsence() async throws {
        let modes = Record<String>()
        let fixture = try service(modes)
        try await fixture.withSession { _ in
            let (desk, id) = try await lose(fixture)
            let form = try XCTUnwrap(desk.request)
            for mode in ["foreign", "expired", "offline"] {
                modes.add(mode)
                _ = try? await desk.recover(id, for: form)
                XCTAssertNil(desk.retry)
                XCTAssertEqual(desk.result, .pending(id))
            }
            modes.add("missing")
            _ = try await desk.recover(id, for: form)
            let original = try XCTUnwrap(desk.retry)
            XCTAssertEqual(fixture.requests(answer).count, 1)
            _ = desk.edit("notes", .string("other"), from: NativeDraftSource().next(), seen: 1)
            XCTAssertThrowsError(try desk.reserveRetry(id, original))
            XCTAssertNil(desk.retry)
            try await desk.flush()
        }
    }

    func testChangedFormRestartSettlesOlderReceiptWithoutTouchingAnotherDraft() async throws {
        let modes = Record<String>()
        let fixture = try service(modes)
        try await fixture.withSession { _ in
            let (desk, id) = try await lose(fixture)
            let scope = try XCTUnwrap(desk.request?.draftScope)
            await fixture.client.close()
            modes.add("changed")
            let client = try await fixture.reopen()
            let reopened = RequestDesk.of(client, target)
            try await reopened.open()
            XCTAssertEqual(reopened.formRevision, 8)
            XCTAssertNotEqual(reopened.request?.draftScope, scope)
            XCTAssertEqual(fixture.requests("/v1/commands/" + id).count, 1)
            let old = try await client.draft(for: scope)
            XCTAssertNil(old)
            XCTAssertEqual(fixture.requests(answer).count, 1)
            await client.close()
        }
    }
}
