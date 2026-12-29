import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOverview
@testable import ChecklistTransport
@testable import ChecklistWatchCore

@MainActor
final class RevocationStatusTests: XCTestCase {
    func testUnknownComputerAfterReconnectRecoversOriginalRevocation() async throws {
        try await checkRelaunch(.unknown, reconnect: true)
    }

    func testMissingComputerAfterRestartRecoversWithoutAnotherAdmission() async throws {
        try await checkRelaunch(.absent, reconnect: false)
    }

    private func checkRelaunch(_ roster: RevocationScenario.Roster, reconnect: Bool) async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true, roster: roster)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let (_, _, id) = try await scenario.interrupt(using: fixture)
            await fixture.client.close()
            let client = try await fixture.reopen()
            do {
                try await checkRoster(scenario, client: client)
                if reconnect { _ = try await client.recoverCommand(id) }
                try await checkStatus(client: client, id: id)
            } catch {
                await client.close()
                throw error
            }
            await client.close()
            XCTAssertEqual(fixture.requests("/v1/commands/\(id)").count, reconnect ? 2 : 1)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            XCTAssertEqual(fixture.requests(RevocationScenario.path).count, 1)
            XCTAssertEqual(scenario.effects.values, [id])
        }
    }

    private func checkRoster(_ scenario: RevocationScenario, client: ChecklistClient) async throws {
        let target = try scenario.target(client: client)
        do {
            _ = try await target.confirm()
            XCTFail("The original enrollment should no longer be selectable")
        } catch WatchIssue.changed {}
        let reads = AgentRosterReads(client: client, windowID: UUID())
        do {
            let current = try await reads.overview(target.selection, coverage: target.coverage)
            XCTAssertEqual(scenario.roster, .unknown)
            XCTAssertEqual(current.computer.id, "unknown")
        } catch ClientError.refused(404, "NOT_FOUND") { XCTAssertEqual(scenario.roster, .absent) }
    }

    private func checkStatus(client: ChecklistClient, id: String) async throws {
        let watcher = try workspace(client)
        let found = try await RevocationStatus.available(in: watcher).first
        let status = try XCTUnwrap(found)
        XCTAssertEqual(status.id, id)
        XCTAssertEqual(status.label, "Design Mac")
        try await assertVerified(status, watcher, id, RevocationScenario.issuer)
        let remaining = try await RevocationStatus.available(in: watcher).first
        XCTAssertNil(remaining)
        try await assertStale(status, in: watcher)
    }

    func testStaleProjectGrantAndOwnerCannotCheckAnotherReceipt() async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true, roster: .unknown)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { scope in
            let (_, _, id) = try await scenario.interrupt(using: fixture)
            let watcher = try workspace(fixture.client)
            let found = try await RevocationStatus.available(in: watcher).first
            let status = try XCTUnwrap(found)
            for other in [try workspace(fixture.client, project: "q"), try workspace(fixture.client, generation: "2")] {
                let pending = try await RevocationStatus.available(in: other).first
                XCTAssertNil(pending)
                try await assertStale(status, in: other)
            }
            watcher.status = .resynchronizing
            try await assertStale(status, in: watcher)
            watcher.status = .current
            await fixture.client.useOtherOwner(scope)
            let foreign = try await RevocationStatus.available(in: watcher).first
            XCTAssertNil(foreign)
            try await assertStale(status, in: watcher)
            XCTAssertTrue(fixture.requests("/v1/commands/\(id)").isEmpty)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        }
    }

    func testWrongIssuerReceiptCannotRetireTheOriginalCommand() async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true, roster: .absent)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let (_, _, id) = try await scenario.interrupt(using: fixture)
            let watcher = try workspace(fixture.client)
            let found = try await RevocationStatus.available(in: watcher).first
            let status = try XCTUnwrap(found)
            scenario.receiptIssuer.add("another-enrollment")
            do {
                _ = try await status.check(in: watcher)
                XCTFail("The receipt named a different enrollment")
            } catch ClientError.invalidResponse {}
            let retained = try await RevocationStatus.available(in: watcher).first
            XCTAssertEqual(retained?.id, id)
            scenario.receiptIssuer.add(RevocationScenario.issuer)
            try await checkStatus(client: fixture.client, id: id)
            XCTAssertEqual(scenario.effects.values, [id])
        }
    }

    func testUnavailableFirstReceiptDoesNotHideSettledSecondComputer() async throws {
        try await checkPair(unavailableFirst: true)
    }

    func testSecondComputerCanBeCheckedBeforeUnavailableFirstReceipt() async throws {
        try await checkPair(unavailableFirst: false)
    }

    private func checkPair(unavailableFirst: Bool) async throws {
        let a = RevocationScenario(moveDuringSigning: false, loseReply: true)
        let b = RevocationScenario(moveDuringSigning: false, loseReply: true, roster: .absent, second: true)
        // After A's write the service knows only B. Looking up A returns a plain 404.
        let fixture = try OwnerFixture { request, reply, service in
            (a.effects.values.isEmpty ? a : b).respond(request, reply, service)
        }
        try await fixture.withSession { _ in
            let (_, _, first) = try await a.interrupt(using: fixture)
            let (_, _, second) = try await b.interrupt(using: fixture)
            await fixture.client.close()
            let client = try await fixture.reopen()
            do {
                try await checkRoster(b, client: client)
                _ = try await client.recoverCommand(second)
                let watcher = try workspace(client)
                let rows = try await RevocationStatus.available(in: watcher)
                XCTAssertEqual(Set(rows.map(\.id)), [first, second])
                let waiting = try XCTUnwrap(rows.first { $0.id == first })
                XCTAssertEqual(waiting.label, "Design Mac")
                if unavailableFirst { try await assertPending(waiting, watcher, first) }
                let ready = try XCTUnwrap(rows.first { $0.id == second })
                XCTAssertEqual(ready.label, "Studio Mac")
                try await assertVerified(ready, watcher, second, b.enrollment)
                XCTAssertEqual(fixture.requests("/v1/commands/\(first)").count, unavailableFirst ? 1 : 0)
                let remaining = try await RevocationStatus.available(in: watcher)
                XCTAssertEqual(remaining.map(\.id), [first])
                if !unavailableFirst { try await assertPending(waiting, watcher, first) }
                try await assertStale(ready, in: watcher)
            } catch {
                await client.close()
                throw error
            }
            await client.close()
            XCTAssertEqual(fixture.requests("/v1/commands/\(first)").count, 1)
            XCTAssertEqual(fixture.requests("/v1/commands/\(second)").count, 2)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
            XCTAssertEqual(fixture.requests(a.route).count, 1)
            XCTAssertEqual(fixture.requests(b.route).count, 1)
            XCTAssertEqual(a.effects.values, [first])
            XCTAssertEqual(b.effects.values, [second])
        }
    }

    private func assertPending(_ row: RevocationStatus, _ watcher: WatchModel, _ id: String) async throws {
        let result = try await row.check(in: watcher)
        XCTAssertTrue(result.isPending)
        XCTAssertEqual(result.id, id)
    }

    private func assertVerified(_ row: RevocationStatus, _ watcher: WatchModel, _ id: String, _ issuer: String) async throws {
        guard case .committed(let recovered, let data) = try await row.check(in: watcher) else {
            return XCTFail("Expected a verified revocation")
        }
        XCTAssertEqual(recovered, id)
        XCTAssertEqual(data["issuer_id"].string, issuer)
    }

    func testAccessDenialWithoutOriginalReceiptFencesOwnerAndKeepsCommand() async throws {
        for wrongID in [false, true] {
            let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true)
            let fixture = try OwnerFixture { request, reply, service in
                guard request.path.hasPrefix("/v1/commands/") else { return scenario.respond(request, reply, service) }
                var body: [String: Any] = ["error": ["code": "FORBIDDEN"]]
                if wrongID {
                    body["command_id"] = UUID().uuidString.lowercased()
                    body["command_outcome"] = "rejected"
                }
                reply.json(403, body, headers: ["Cache-Control": "no-store"])
                return true
            }
            try await fixture.withSession { _ in
                let (_, _, id) = try await scenario.interrupt(using: fixture)
                let watcher = try workspace(fixture.client)
                let rows = try await RevocationStatus.available(in: watcher)
                let row = try XCTUnwrap(rows.first)
                do {
                    _ = try await row.check(in: watcher)
                    XCTFail("An unbound denial cannot resolve a command")
                } catch ClientError.outcomeUnknown(let original) { XCTAssertEqual(original, id) }
                let scope = try? await fixture.client.currentScope()
                XCTAssertNil(scope)
                let pending = try await fixture.client.pendingCommandIDs()
                XCTAssertEqual(pending, [id])
            }
        }
    }

    func testRejectedReceiptEndsThePendingCheckWithAnExplanation() async throws {
        try await checkRejection("FORBIDDEN", message: "no longer eligible")
    }

    func testRetainedNotFoundRejectionIsDistinctFromMissingReceipt() async throws {
        try await checkRejection("NOT_FOUND", message: "could not be found")
    }

    private func checkRejection(_ code: String, message: String) async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            _ = try await scenario.interrupt(using: fixture)
            let watcher = try workspace(fixture.client)
            let found = try await RevocationStatus.available(in: watcher).first
            let status = try XCTUnwrap(found)
            scenario.refused.add(code)
            do {
                _ = try await status.check(in: watcher)
                XCTFail("A terminal rejection cannot verify revocation")
            } catch let refusal as RevocationStatus.Refusal {
                XCTAssertTrue(refusal.message.contains(message))
            }
            let remaining = try await RevocationStatus.available(in: watcher).first
            XCTAssertNil(remaining)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        }
    }

    func testEarlierSelectionKeyStillWorksOnlyInTheConfirmedSheet() async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { scope in
            let (action, confirmed, id) = try await scenario.interrupt(using: fixture)
            try await fixture.client.keepOnlySelectionKey(scope)
            let status = try await RevocationStatus.available(in: workspace(fixture.client)).first
            XCTAssertNil(status)
            let pending = try await action.pending(confirmed)
            XCTAssertEqual(pending, id)
            let result = try await action.recover(id, confirmed: confirmed)
            XCTAssertEqual(result.id, id)
            XCTAssertFalse(result.isPending)
        }
    }

    private func workspace(_ client: ChecklistClient, project: String = "p", generation: String = "1") throws -> WatchModel {
        let watcher = WatchModel()
        watcher.client = client
        watcher.status = .current
        watcher.selectedProject = WatchID(project, project)
        let row = try XCTUnwrap(WatchRow(wire(["id": project, "project_id": project, "grant_generation": generation])))
        watcher.projects = .loaded([row])
        return watcher
    }

    private func assertStale(_ status: RevocationStatus, in watcher: WatchModel) async throws {
        do {
            _ = try await status.check(in: watcher)
            XCTFail("A stale status action must refuse before lookup")
        } catch ClientError.stale {}
    }
}

private extension ChecklistClient {
    func keepOnlySelectionKey(_ scope: InstallationScope) throws {
        var saved = try journal(scope)
        let feature = try XCTUnwrap(saved.commands.first?.feature)
        saved.commands[0].feature = CommandFeature(scope: feature.scope)
        try save(saved, scope: scope)
    }

    func useOtherOwner(_ scope: InstallationScope) {
        let other = InstallationScope(origin: scope.origin, serverID: scope.serverID, incarnation: scope.incarnation,
            authorityEpoch: scope.authorityEpoch, issuer: "another-owner", issuerGeneration: scope.issuerGeneration)
        binding = OwnerBinding(scope: other, refresh: nil)
    }
}
