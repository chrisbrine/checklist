import ChecklistTestFixtures
import Darwin
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistNativeHandoff
@testable import ChecklistOverview
@testable import ChecklistTransport

final class MachineRevocationAppTests: XCTestCase {
    func testInstallerComputerIDEntryUsesExactDispatchName() {
        XCTAssertTrue(MachineApprovalCommand.handles("--record-local-computer-id"))
        XCTAssertFalse(MachineApprovalCommand.handles("--record-local-computer"))
        XCTAssertFalse(MachineApprovalCommand.handles("--record-local-computer-id-override"))
    }

    func testApprovalCommandsSelectTheirPolicy() throws {
        let expected: [(String, MachineApprovalIntent.Policy)] = [
            ("--approve-machine", .cli), ("--approve-mac-machine", .mac), ("--approve-container-machine", .container),
        ]
        for (command, policy) in expected {
            XCTAssertTrue(MachineApprovalCommand.handles(command))
            let invocation = try MachineApprovalCommand.Invocation([command, "digest", "owner", "1"])
            guard case .approval(let selected) = invocation.destination else { return XCTFail("Expected an approval") }
            XCTAssertEqual(selected, policy)
            XCTAssertEqual(invocation.use, .approval)
            XCTAssertEqual(invocation.pairsMac, policy == .mac)
            XCTAssertThrowsError(try MachineApprovalCommand.Invocation([command, "extra", "digest", "owner", "1"]))
        }
        XCTAssertFalse(MachineApprovalCommand.handles("--approve-container-machine-other"))
    }

    func testDispatchAndPrivatePeerFence() throws {
        XCTAssertTrue(MachineApprovalCommand.handles("--approve-machine"))
        XCTAssertTrue(MachineApprovalCommand.handles("--revoke-computer"))
        XCTAssertFalse(MachineApprovalCommand.handles("--approve-machine-other"))
        let arguments = ["--revoke-computer", "fixture-issuer", "digest", "owner", "1"]
        let invocation = try MachineApprovalCommand.Invocation(arguments)
        guard case .revocation(let target) = invocation.destination else { return XCTFail("Expected a revocation target") }
        XCTAssertEqual(target.issuer, "fixture-issuer")
        XCTAssertEqual(invocation.use, .revocation)
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(Array(arguments.dropLast())))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--revoke-computer", "unknown", "digest", "owner", "1"]))

        let pipe = Pipe()
        XCTAssertThrowsError(try MachineApprovalChannel(descriptor: pipe.fileHandleForReading.fileDescriptor))
        var descriptors: [Int32] = [-1, -1]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &descriptors), 0)
        defer { for descriptor in descriptors where descriptor >= 0 { close(descriptor) } }
        XCTAssertThrowsError(try MachineApprovalChannel(descriptor: descriptors[0]))
    }

    func testPhysicalComputerSignsOnlySelectedSessionsEnrolledIssuer() async throws {
        let scenario = RevocationScenario(moveDuringSigning: false)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(client: fixture.client)
            let confirmed = try await target.confirm()
            XCTAssertEqual(confirmed.identity, RevocationScenario.issuer)
            fixture.device.permit()
            guard case .committed = try await target.send(confirmed) else { return XCTFail("Expected a committed revocation") }
            XCTAssertEqual(fixture.requests(RevocationScenario.path).count, 1)
            XCTAssertTrue(fixture.requests("/v1/auth/issuers/physical-fixture/revoke").isEmpty)
        }
    }

    func testChangedEnrollmentAfterConfirmationNeverSendsRevocation() async throws {
        let scenario = RevocationScenario(moveDuringSigning: true)
        let fixture = try OwnerFixture(onPresence: scenario.activateChange, route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(client: fixture.client)
            let confirmed = try await target.confirm()
            XCTAssertEqual(confirmed.identity, RevocationScenario.issuer)
            fixture.device.permit()
            do {
                _ = try await target.send(confirmed)
                XCTFail("A moved session must not revoke its previous enrollment")
            } catch WatchIssue.changed { }
            XCTAssertTrue(fixture.requests(RevocationScenario.path).isEmpty)
            XCTAssertTrue(fixture.requests("/v1/auth/issuers/fixture-other/revoke").isEmpty)
        }
    }

    func testInterruptedRevocationSurvivesRestartAndReconnectUntilVerified() async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, loseReply: true)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let (target, confirmed, id) = try await scenario.interrupt(using: fixture)
            let second = try await target.send(confirmed)
            XCTAssertEqual(second, .pending(id))
            let client = try await fixture.reopen()
            do {
                try await checkReopenedRevocation(scenario, client: client, id: id)
            } catch {
                await client.close()
                throw error
            }
            await client.close()
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            XCTAssertEqual(fixture.requests(RevocationScenario.path).count, 1)
            XCTAssertEqual(scenario.effects.values, [id])
            XCTAssertEqual(fixture.requests("/v1/commands/\(id)").count, 2)
        }
    }

    private func checkReopenedRevocation(_ scenario: RevocationScenario, client: ChecklistClient, id: String) async throws {
        let target = try scenario.target(client: client)
        let current = try await target.confirm()
        let before = try await target.pending(current)
        XCTAssertEqual(before, id)
        _ = try await client.recoverCommand(id)
        let after = try await target.pending(current)
        XCTAssertEqual(after, id)
        guard case .committed(let recovered, let data) = try await target.recover(id, confirmed: current) else {
            return XCTFail("Expected verified revocation")
        }
        XCTAssertEqual(recovered, id)
        XCTAssertEqual(data["issuer_id"].string, RevocationScenario.issuer)
        let remaining = try await client.pendingCommandIDs(includeSettledFeatures: true)
        XCTAssertTrue(remaining.isEmpty)
    }

    func testRevocationRejectsForeignAndStaleChoicesBeforeReceiptLookup() async throws {
        let scenario = RevocationScenario(moveDuringSigning: true, loseReply: true)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { scope in
            let client = fixture.client
            let (target, confirmed, id) = try await scenario.interrupt(using: fixture)
            let foreign = InstallationScope(origin: scope.origin, serverID: scope.serverID, incarnation: scope.incarnation,
                authorityEpoch: scope.authorityEpoch, issuer: "another-owner", issuerGeneration: scope.issuerGeneration)
            let otherOwner = AgentComputerAction.Confirmed(scope: foreign, identity: confirmed.identity)
            try await assertStale(target, id: id, confirmed: otherOwner)
            try await assertStale(target, id: UUID().uuidString.lowercased(), confirmed: confirmed)
            for other in [try scenario.target(client: client, projectID: "q"), try scenario.target(client: client, grant: "2")] {
                let snapshot = try await other.confirm()
                let pending = try await other.pending(snapshot)
                XCTAssertNil(pending)
                try await assertStale(other, id: id, confirmed: snapshot)
            }
            scenario.activateChange()
            do {
                _ = try await target.recover(id, confirmed: confirmed)
                XCTFail("Moved enrollment accepted an old confirmation")
            } catch WatchIssue.changed { }
            let moved = try await target.confirm()
            let pending = try await target.pending(moved)
            XCTAssertNil(pending)
            try await assertStale(target, id: id, confirmed: moved)
            XCTAssertTrue(fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.isEmpty)
            XCTAssertEqual(scenario.effects.values, [id])
        }
    }

    private func assertStale(_ target: AgentComputerAction, id: String, confirmed: AgentComputerAction.Confirmed) async throws {
        do {
            _ = try await target.recover(id, confirmed: confirmed)
            XCTFail("Expected recovery to reject a mismatched command")
        } catch ClientError.stale { }
    }

    func testUnavailableRevocationChecksOriginalReceiptAndDoesNotResend() async throws {
        for status in [404, 501] { try await assertUnavailable(status) }
    }

    private func assertUnavailable(_ status: Int) async throws {
        let scenario = RevocationScenario(moveDuringSigning: false, routeStatus: status)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            let target = try scenario.target(client: fixture.client)
            let confirmed = try await target.confirm()
            fixture.device.permit()
            do {
                _ = try await target.send(confirmed)
                XCTFail("Expected verified route unavailability")
            } catch let error as ClientError { XCTAssertTrue(error.isUnavailableProjection) }
            let writes = fixture.requests(RevocationScenario.path)
            XCTAssertEqual(writes.count, 1)
            let write = try XCTUnwrap(writes.first)
            let command = try XCTUnwrap(write.headers["checklist-command-id"])
            XCTAssertEqual(fixture.requests("/v1/commands/\(command)").count, 1)
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
        }
    }

    func testHistoricalLabelsNeverFallBackToComputerOrDisplayIssuerAsPhysicalName() throws {
        let legacy = try AgentComputer(wire(["machine_id": "machine-record-confirmed-123456", "label": "Computer"]))
        XCTAssertEqual(legacy.label, "Unnamed computer")
        XCTAssertEqual(legacy.nameHelp, "machine-…d-123456")
        let named = try AgentComputer(wire(["machine_id": "fixture", "name": "Computer", "label": " Studio Mac "]))
        XCTAssertEqual(named.label, "Studio Mac")
        let physical = try AgentRosterComputer(wire(RevocationScenario.computer))
        XCTAssertEqual(physical.label, "Design Mac")
        XCTAssertEqual(physical.platform, "macos")
        XCTAssertNil(physical.legacyIssuer)
    }
}

final class RevocationScenario: Sendable {
    enum Roster { case retained, unknown, absent }
    let roster: Roster
    let receiptIssuer = Record<String>()
    let refused = Record<String>()
    static let issuer = "fixture-machine-one"
    static let path = "/v1/auth/issuers/\(issuer)/revoke"
    static let computer = ["computer_id": "physical-fixture", "name": "Design Mac", "platform": "macos", "name_source": "reported"]
    private let second: Bool
    var enrollment: String { second ? "fixture-machine-two" : Self.issuer }
    var route: String { "/v1/auth/issuers/\(enrollment)/revoke" }
    private var session: String { second ? "second" : "selected" }
    private var host: [String: String] {
        second ? ["computer_id": "physical-two", "name": "Studio Mac", "platform": "macos", "name_source": "reported"] : Self.computer
    }
    private let moved = Record<Bool>()
    private let moveDuringSigning: Bool
    private let routeStatus: Int?
    private let loseReply: Bool
    let effects = Record<String>()

    init(moveDuringSigning: Bool, routeStatus: Int? = nil, loseReply: Bool = false, roster: Roster = .retained, second: Bool = false) {
        self.second = second
        self.roster = roster
        self.loseReply = loseReply
        self.moveDuringSigning = moveDuringSigning
        self.routeStatus = routeStatus
    }

    func interrupt(using fixture: OwnerFixture) async throws
        -> (AgentComputerAction, AgentComputerAction.Confirmed, String) {
        let target = try self.target(client: fixture.client)
        let confirmed = try await target.confirm()
        fixture.device.permit()
        guard case .pending(let id) = try await target.send(confirmed) else {
            XCTFail("Expected lost reply")
            throw ClientError.invalidResponse
        }
        return (target, confirmed, id)
    }

    func activateChange() { if moveDuringSigning { _ = moved.add(true) } }

    func target(client: ChecklistClient, projectID: String = "p", grant: String = "1") throws -> AgentComputerAction {
        let project = AgentProjectIdentity(id: projectID, name: "Project")
        let computer = try AgentRosterComputer(wire(host))
        let agent = try AgentRosterAgent(wire(rosterAgent(session)), project: projectID)
        let selection = AgentSelection(project: project, computer: computer, agent: agent)
        return .init(reads: AgentReads(client: client), computer: computer, selection: selection,
                     coverage: .init(project: projectID, generation: grant))
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/agents/\(session)/overview":
            overview(request, reply: reply)
        case "/v1/agents": legacy(request, reply: reply)
        case self.route:
            guard let id = request.headers["checklist-command-id"], request.body == Data("{}".utf8),
                  service.verifiesCommand(request, normalizedArguments: ["issuer_id": enrollment]) else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            respondToWrite(id, reply: reply)
        case let path where path.hasPrefix("/v1/commands/") && request.method == "GET":
            if let id = effects.values.first, path == "/v1/commands/" + id {
                respondToLookup(id, reply: reply)
            } else {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            }
        default: return false
        }
        return true
    }

    private func respondToLookup(_ id: String, reply: LoopbackHTTPS.Reply) {
        if let code = refused.values.last {
            reply.json(code == "NOT_FOUND" ? 404 : 403, ["command_id": id, "command_outcome": "rejected",
                "error": ["code": code, "details": [String: String]()]], headers: ["Cache-Control": "no-store"])
        } else {
            reply.json(["command_id": id, "command_outcome": "succeeded",
                        "data": ["issuer_id": receiptIssuer.values.last ?? enrollment]], headers: ["Cache-Control": "no-store"])
        }
    }

    private func respondToWrite(_ id: String, reply: LoopbackHTTPS.Reply) {
        if let routeStatus {
            let code = routeStatus == 404 ? "NOT_FOUND" : "NOT_IMPLEMENTED"
            reply.json(routeStatus, ["error": ["code": code]], headers: ["Cache-Control": "no-store"])
            return
        }
        effects.add(id)
        if loseReply { reply.drop() }
        else { reply.json(OwnerFixture.receipt(id, data: ["issuer_id": enrollment])) }
    }

    private var currentRoster: Roster { effects.values.isEmpty ? .retained : roster }

    private func overview(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        if currentRoster == .absent {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            return
        }
        var data = rosterAgent(session)
        data["computer"] = currentRoster == .unknown
            ? ["computer_id": "unknown", "name": "Host identity unavailable", "name_source": "derived"] : host
        data["projects"] = [["id": agentArgs(request)["project_id"] ?? "p", "name": "Project"]]
        data["received"] = ["items": [], "next": NSNull()]
        OwnerFixture.respond(reply, data: data)
    }

    private func legacy(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        if currentRoster != .retained {
            let unknown = currentRoster == .unknown
            if let machine = agentArgs(request)["machine_id"] {
                agentPage(reply, unknown && machine == "unknown" ? [agentSession(session, machine: nil)] : [])
            } else {
                agentPage(reply, unknown ? [["machine_id": "unknown", "label": "Computer unknown"]] : [])
            }
            return
        }
        let other = "fixture-other"
        if let machine = agentArgs(request)["machine_id"] {
            let selected = moved.values.isEmpty ? enrollment : other
            agentPage(reply, machine == selected ? [agentSession(session, machine: machine)] : [])
        } else {
            agentPage(reply, [["machine_id": enrollment], ["machine_id": other]])
        }
    }
}
