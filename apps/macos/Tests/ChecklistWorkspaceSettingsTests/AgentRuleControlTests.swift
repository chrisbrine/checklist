@testable import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWorkspaceSettings
import Foundation
import XCTest

@MainActor
final class AgentRuleControlTests: XCTestCase {
    nonisolated private static let project = WatchID("project-rule", "project-rule")
    nonisolated private static let settingsPath = "/v1/projects/project-rule/settings"
    nonisolated private static let savePath = "/v1/commands/project_settings_save"
    nonisolated private static let noStore = ["Cache-Control": "no-store"]
    nonisolated private static let opID = "ad7346e1-acb1-4f5c-8f65-06c781d050c3"

    func testRuleControlReadsTheCurrentProjectAndRequiresANativeConfirmation() async throws {
        let rules = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.settingsPath else { return false }
            OwnerFixture.respond(reply, data: Self.settings(11, rules.values.last ?? "unknown"))
            return true
        }
        try await fixture.withSession { _ in
            let controller = AgentRuleController()
            await controller.prepareChange(client: fixture.client, project: Self.project, archived: true)
            XCTAssertNil(controller.confirmation)
            XCTAssertTrue(fixture.requests(Self.settingsPath).isEmpty)
            await controller.prepareChange(client: fixture.client, project: Self.project, archived: false)
            XCTAssertNil(controller.confirmation)
            XCTAssertEqual(controller.issue, .changed)
            for rule in [AgentRule.allowed, .ownerOnly] {
                rules.add(rule.rawValue)
                await controller.prepareChange(client: fixture.client, project: Self.project, archived: false)
                let change = try XCTUnwrap(controller.confirmation)
                XCTAssertEqual(change.previous, rule)
                XCTAssertNotEqual(change.target, rule)
                XCTAssertEqual(change.revision, 11)
                controller.cancel()
            }
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(fixture.requests(Self.savePath).isEmpty)
        }
    }

    func testConfirmationCancelAndReloadSendNoAdmissionAndKeepDraft() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.settingsPath else { return false }
            OwnerFixture.respond(reply, data: Self.settings(8, "owner_only")); return true
        }
        try await fixture.withSession { _ in
            let before = fixture.device.signaturesProduced
            let controller = try await Self.preparedController(using: fixture.client)
            XCTAssertNotNil(controller.confirmation)
            XCTAssertEqual(controller.confirmation?.revision, 8)
            controller.cancel()
            XCTAssertNil(controller.confirmation)
            XCTAssertEqual(controller.choice, .allowed)
            await controller.confirm(client: fixture.client) { XCTFail("Cancelled confirmation sent") }
            XCTAssertNil(controller.pending)
            XCTAssertEqual(fixture.device.signaturesProduced, before)
        }
        XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        XCTAssertTrue(fixture.requests("/v1/auth/owner/challenges").isEmpty)
        XCTAssertTrue(fixture.requests(Self.savePath).isEmpty)
    }

    func testForeignProjectAndInstallationSwitchCannotAuthorizeAnEdit() async throws {
        let first = try OwnerFixture { request, reply, _ in
            guard request.path == Self.settingsPath else { return false }
            OwnerFixture.respond(reply, data: Self.settings(8, "owner_only"))
            return true
        }
        try await first.withSession { _ in
            let controller = try await Self.preparedController(using: first.client)
            let other = try OwnerFixture { _, _, _ in false }
            try await other.withSession { _ in
                await controller.confirm(client: other.client) { XCTFail("Installation changed") }
                XCTAssertEqual(controller.issue, .stale)
                XCTAssertTrue(other.requests("/v1/command-admissions").isEmpty)
            }
            await controller.beginConfirmation(client: first.client, project: WatchID("wrong", Self.project.id),
                                                observed: try wire(Self.settings(8, "owner_only")))
            XCTAssertNil(controller.confirmation)
            XCTAssertEqual(first.requests(Self.settingsPath).count, 1)
        }
        XCTAssertTrue(first.requests("/v1/command-admissions").isEmpty)
    }

    func testStaleRevisionChangedRulePresenceDriftAndConflictRefuseWithDraftIntact() async throws {
        let state = Record<(Int, String)>(), bumpOnPresence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { if !bumpOnPresence.values.isEmpty { state.add((9, "owner_only")) } }) { request, reply, _ in
            guard request.path == Self.settingsPath else { return false }
            let current = state.values.last ?? (8, "owner_only")
            OwnerFixture.respond(reply, data: Self.settings(current.0, current.1))
            return true
        }
        try await fixture.withSession { _ in
            let observed = try wire(Self.settings(8, "owner_only"))
            let controller = AgentRuleController(); controller.select(.allowed, current: .ownerOnly)
            let before = fixture.device.signaturesProduced
            state.add((9, "owner_only"))
            await controller.beginConfirmation(client: fixture.client, project: Self.project, observed: observed)
            XCTAssertEqual(controller.issue, .changed); XCTAssertNil(controller.confirmation); XCTAssertEqual(controller.choice, .allowed)

            state.add((8, "owner_only"))
            await controller.beginConfirmation(client: fixture.client, project: Self.project, observed: observed)
            state.add((8, "allowed"))
            await controller.confirm(client: fixture.client, onCommit: {})
            XCTAssertEqual(controller.issue, .changed); XCTAssertNil(controller.confirmation); XCTAssertEqual(controller.choice, .allowed)

            state.add((8, "owner_only")); bumpOnPresence.add(true); fixture.device.permit()
            await controller.beginConfirmation(client: fixture.client, project: Self.project, observed: observed)
            await controller.confirm(client: fixture.client, onCommit: {})
            XCTAssertEqual(controller.issue, .changed); XCTAssertNil(controller.confirmation); XCTAssertEqual(controller.choice, .allowed)
            XCTAssertEqual(fixture.device.signaturesProduced, before)
        }
        XCTAssertTrue(fixture.requests(Self.savePath).isEmpty)
        try await verifyServerConflict412()
    }

    private func verifyServerConflict412() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.settingsPath: OwnerFixture.respond(reply, data: Self.settings(8, "owner_only"))
            case Self.savePath:
                guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"] else { return false }
                reply.json(412, OwnerFixture.receipt(id, data: [:], code: "REVISION_CONFLICT"), headers: Self.noStore)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let controller = try await Self.confirmed(using: fixture)
            XCTAssertEqual(controller.issue, .changed); XCTAssertNil(controller.confirmation); XCTAssertEqual(controller.choice, .allowed)
        }
        XCTAssertEqual(fixture.requests(Self.savePath).count, 1)
    }

    func testLostReplyAndRelaunchReconcileSingleAdmission() async throws {
        let committedID = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.settingsPath:
                let fresh = committedID.values.isEmpty
                OwnerFixture.respond(reply, data: Self.settings(fresh ? 8 : 9, fresh ? "owner_only" : "allowed"))
            case Self.savePath:
                guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"] else { return false }
                committedID.add(id); reply.drop()
            default:
                guard let id = committedID.values.first, request.path == "/v1/commands/" + id else { return false }
                reply.json(OwnerFixture.receipt(id, data: ["id": "project-rule", "revision": 9]), headers: Self.noStore)
            }
            return true
        }
        try await fixture.withSession { _ in
            let controller = try await Self.confirmed(using: fixture)
            let pendingID = try XCTUnwrap(controller.pending?.commandID)
            XCTAssertEqual(pendingID, committedID.values.first)

            let reopened = try await fixture.reopen()
            let stream = try await fixture.startStream(reopened)
            let restored = AgentRuleController()
            await restored.restore(client: reopened, project: Self.project)
            XCTAssertEqual(restored.pending?.commandID, pendingID)
            XCTAssertEqual(restored.choice, .allowed)
            var commits = 0
            await restored.confirm(client: reopened) { XCTFail("A reload must never submit") }
            await restored.reconcile(client: reopened) { commits += 1 }
            let next = AgentRuleController()
            await next.restore(client: reopened, project: Self.project)
            XCTAssertNil(next.pending)
            stream.cancel(); _ = await stream.result; await reopened.close()
            XCTAssertEqual(commits, 1); XCTAssertNil(restored.pending); XCTAssertNil(restored.choice)
        }
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        let posts = fixture.requests(Self.savePath)
        XCTAssertEqual(posts.count, 1)
        let posted = try XCTUnwrap(posts.first?.fields)
        XCTAssertEqual(Set(posted.keys), ["project_id", "expected_revision", "policy"])
        XCTAssertEqual(posted["project_id"] as? String, Self.project.project)
        XCTAssertEqual(posted["expected_revision"] as? Int, 8)
        XCTAssertEqual(posted["policy"] as? [String: String], ["agent_rule_changes": "allowed"])
    }

    func testAcceptedWaitsAndLostBeforeServerRetriesOrRefusesStale() async throws {
        try await verifyAcceptedThenCommitted()
        try await verifyLostBeforeServer(staleOnRetry: false)
        try await verifyLostBeforeServer(staleOnRetry: true)
    }

    private func verifyAcceptedThenCommitted() async throws {
        let acceptedID = Record<String>(), checks = Record<Int>()
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.settingsPath: OwnerFixture.respond(reply, data: Self.settings(8, "owner_only"))
            case Self.savePath:
                guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"] else { return false }
                acceptedID.add(id)
                reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": Self.opID], headers: Self.noStore)
            default:
                guard let id = acceptedID.values.first, request.path == "/v1/commands/" + id else { return false }
                if checks.add(1) == 1 {
                    reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": Self.opID], headers: Self.noStore)
                } else { reply.json(OwnerFixture.receipt(id, data: ["id": "project-rule", "revision": 9]), headers: Self.noStore) }
            }
            return true
        }
        try await fixture.withSession { _ in
            let controller = try await Self.confirmed(using: fixture)
            var commits = 0
            await controller.reconcile(client: fixture.client, retryIfAbsent: true) { commits += 1 }
            XCTAssertEqual(commits, 0); XCTAssertNotNil(controller.pending)
            await controller.reconcile(client: fixture.client, retryIfAbsent: true) { commits += 1 }
            XCTAssertEqual(commits, 1); XCTAssertNil(controller.pending)
        }
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        XCTAssertEqual(fixture.requests(Self.savePath).count, 1)
    }

    private func verifyLostBeforeServer(staleOnRetry: Bool) async throws {
        let posted = Record<String>(), bumped = Record<Bool>()
        let fixture = try Self.lostBeforeServerFixture(posted: posted, bumped: bumped)
        try await fixture.withSession { _ in
            let controller = try await Self.confirmed(using: fixture, permits: 2)
            let signedAfterFirst = fixture.device.signaturesProduced
            var commits = 0
            await controller.reconcile(client: fixture.client, retryIfAbsent: false) { commits += 1 }
            XCTAssertEqual(commits, 0); XCTAssertNotNil(controller.pending)
            if staleOnRetry { bumped.add(true) }
            await controller.reconcile(client: fixture.client, retryIfAbsent: true) { commits += 1 }
            XCTAssertNil(controller.pending)
            if staleOnRetry {
                XCTAssertEqual(commits, 0); XCTAssertEqual(controller.issue, .changed)
                XCTAssertEqual(controller.choice, .allowed); XCTAssertEqual(fixture.device.signaturesProduced, signedAfterFirst)
            } else { XCTAssertEqual(commits, 1); XCTAssertNil(controller.choice) }
        }
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        XCTAssertEqual(posted.values.count, staleOnRetry ? 1 : 2)
        if !staleOnRetry { XCTAssertEqual(posted.values[0], posted.values[1]) }
    }

    private static func lostBeforeServerFixture(posted: Record<String>, bumped: Record<Bool>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case settingsPath:
                OwnerFixture.respond(reply, data: settings(bumped.values.isEmpty ? 8 : 9, "owner_only"))
            case savePath:
                guard service.verifiesCommand(request, projectIDInBody: true), let id = request.headers["checklist-command-id"] else { return false }
                if posted.add(id) == 1 { reply.drop() }
                else { reply.json(OwnerFixture.receipt(id, data: ["id": "project-rule", "revision": 9]), headers: noStore) }
            default:
                guard request.path.hasPrefix("/v1/commands/") else { return false }
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: noStore)
            }
            return true
        }
    }

    private static func confirmed(using fixture: OwnerFixture, permits: Int = 1) async throws -> AgentRuleController {
        let controller = try await preparedController(using: fixture.client)
        fixture.device.permit(permits)
        await controller.confirm(client: fixture.client) { XCTFail("No immediate success expected") }
        return controller
    }

    private static func preparedController(using client: ChecklistClient) async throws -> AgentRuleController {
        let controller = AgentRuleController()
        controller.select(.allowed, current: .ownerOnly)
        await controller.beginConfirmation(client: client, project: project, observed: try wire(settings(8, "owner_only")))
        return controller
    }

    nonisolated private static func settings(_ revision: Int, _ rule: String) -> [String: Any] {
        ["id": "project-rule", "revision": revision, "policy": ["agent_rule_changes": rule]]
    }
}
