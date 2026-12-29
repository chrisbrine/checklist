import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOverview
import ChecklistTransport

final class AgentComputerActionTests: XCTestCase {
    func testGiveFullAccessSignsTheSelectedSessionsIssuer() async throws {
        let scenario = ComputerActionScenario()
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(fixture.client)
            let confirmed = try await target.confirm()
            XCTAssertEqual(confirmed.identity, ComputerActionScenario.issuer)
            fixture.device.permit()
            guard case .committed = try await target.send(confirmed) else { return XCTFail("Expected verified full access") }
            XCTAssertEqual(fixture.requests(scenario.path).count, 1)
            XCTAssertTrue(fixture.requests("/v1/auth/issuers/other-enrollment/grants").isEmpty)
        }
    }

    func testChangedComputerOrIssuerAfterConfirmationCannotBeSigned() async throws {
        for response: ComputerActionScenario.Response in [.changeComputerOnPresence, .moveEnrollmentOnPresence] {
            let scenario = ComputerActionScenario(response: response)
            let fixture = try OwnerFixture(onPresence: scenario.moveOnPresence, route: scenario.respond)
            try await fixture.withSession { _ in
                let target = try scenario.target(fixture.client)
                let confirmed = try await target.confirm()
                fixture.device.permit()
                do {
                    _ = try await target.send(confirmed)
                    XCTFail("A changed target cannot be approved")
                } catch WatchIssue.changed { }
                XCTAssertTrue(fixture.requests(scenario.path).isEmpty)
            }
        }
    }

    func testLostGrantReceiptReopensAndOnlyLooksUpOriginalCommand() async throws {
        let scenario = ComputerActionScenario(response: .loseWriteResponse)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(fixture.client)
            let confirmed = try await target.confirm()
            fixture.device.permit()
            guard case .pending(let id) = try await target.send(confirmed) else {
                return XCTFail("Expected unresolved owner receipt")
            }
            let reopened = try scenario.target(fixture.client)
            let current = try await reopened.confirm()
            let entry = try await reopened.pending(current)
            let pending = try XCTUnwrap(entry)
            XCTAssertEqual(pending, id)
            guard case .committed = try await reopened.recover(pending, confirmed: current) else {
                return XCTFail("Expected the original command receipt")
            }
            let finished = try await reopened.pending(current)
            XCTAssertNil(finished)
            XCTAssertEqual(fixture.requests(scenario.path).count, 1)
            XCTAssertEqual(fixture.requests("/v1/commands/\(id)").count, 1)
        }
    }

    func testIneligibleEnrollmentPreservesTerminalRefusal() async throws {
        let scenario = ComputerActionScenario(response: .forbidden)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(fixture.client)
            let confirmed = try await target.confirm()
            fixture.device.permit()
            do {
                _ = try await target.send(confirmed)
                XCTFail("Expected server refusal")
            } catch ClientError.refused(403, "FORBIDDEN") { }
            XCTAssertEqual(fixture.requests(scenario.path).count, 1)
        }
    }
}

private final class ComputerActionScenario: Sendable {
    enum Response: Sendable { case commit, changeComputerOnPresence, moveEnrollmentOnPresence, loseWriteResponse, forbidden }

    static let host = "00000000-0000-4000-8000-000000000021"
    static let issuer = "fixture-enrollment"
    private static let oldName = "Studio Mac"
    private static let other = "other-enrollment"
    private let moves = Record<Bool>()
    private let writes = Record<String>()
    private let response: Response

    init(response: Response = .commit) { self.response = response }

    var path: String { "/v1/auth/issuers/\(Self.issuer)/grants" }

    func moveOnPresence() { _ = moves.add(true) }

    func target(_ client: ChecklistClient) throws -> AgentComputerAction {
        let computer = try AgentRosterComputer(wire(computerRecord))
        let agent = try AgentRosterAgent(wire(rosterAgent("selected")), project: "p")
        let selection = AgentSelection(project: .init(id: "p", name: "Project"), computer: computer, agent: agent)
        return .init(reads: AgentReads(client: client), computer: computer, selection: selection,
                     coverage: .init(project: "p", generation: "1"), kind: .grantFull)
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/agents/selected/overview": respondToOverview(reply)
        case "/v1/agents": respondToAgents(request, reply)
        case path: respondToWrite(request, reply, service)
        default:
            guard let id = writes.values.first, request.path == "/v1/commands/\(id)" else { return false }
            reply.json(OwnerFixture.receipt(id, data: receipt))
        }
        return true
    }

    private var computerRecord: [String: String] {
        let name = response == .changeComputerOnPresence && !moves.values.isEmpty ? "Different Mac" : Self.oldName
        return ["computer_id": Self.host, "name": name, "platform": "macos", "name_source": "reported"]
    }

    private var receipt: [String: Any] {
        ["issuer_id": Self.issuer, "capabilities": ["full"], "changed": true,
         "project_count": 1, "workspace_count": 1, "session_count": 2]
    }

    private func respondToOverview(_ reply: LoopbackHTTPS.Reply) {
        var data = rosterAgent("selected")
        data["computer"] = computerRecord
        data["projects"] = [["id": "p", "name": "Project"]]
        data["received"] = ["items": [], "next": NSNull()]
        OwnerFixture.respond(reply, data: data)
    }

    private func respondToAgents(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        if let issuer = agentArgs(request)["machine_id"] {
            let selected = response == .moveEnrollmentOnPresence && !moves.values.isEmpty ? Self.other : Self.issuer
            agentPage(reply, issuer == selected ? [agentSession("selected", machine: issuer)] : [])
        } else {
            agentPage(reply, [["machine_id": Self.issuer], ["machine_id": Self.other]])
        }
    }

    private func respondToWrite(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        let expected: [String: Any] = ["issuer_id": Self.issuer, "capabilities": ["full"]]
        let valid = request.fields["capabilities"] as? [String] == ["full"]
        guard let id = request.headers["checklist-command-id"], request.fields.count == 1, valid,
              service.verifiesCommand(request, normalizedArguments: expected) else { return OwnerFixture.refuseOwnerProof(reply) }
        writes.add(id)
        switch response {
        case .loseWriteResponse: reply.drop()
        case .forbidden: reply.json(OwnerFixture.receipt(id, data: [:], code: "FORBIDDEN"))
        default: reply.json(OwnerFixture.receipt(id, data: receipt))
        }
    }
}
