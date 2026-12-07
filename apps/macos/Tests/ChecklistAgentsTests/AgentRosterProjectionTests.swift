import Foundation
import XCTest
@testable import ChecklistApp
import ChecklistTransport

@MainActor
final class AgentRosterProjectionTests: XCTestCase {
    func testProjectComputerAgentOrderScopedWorkAndQuietQuery() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/agents/roster" else { return false }
            let includeQuiet = agentArgs(request)["include_quiet"] == "true"
            let projects = Self.rosterFixture(includeQuiet: includeQuiet)
            rosterPage(reply, projects: projects)
            return true
        }
        try await fixture.withSession { _ in
            let model = AgentsModel()
            model.show(fixture.client, coverage: Self.coverage)
            try await waitForAgents { model.roster.page != nil }
            let rows = try XCTUnwrap(model.roster.page?.rows)
            XCTAssertEqual(rows.map(\.project.name), ["Aster Engine", "Aster Engine", "Harbor", "Aster Engine"])
            XCTAssertEqual(rows.map(\.computer.id), ["mac", "mac", "mac", "linux"])
            XCTAssertEqual(rows.map(\.agent.session.id), ["a", "shared", "shared", "service"])
            let agent = rows[1].agent
            XCTAssertEqual(agent.work.map(\.key), ["A-3", "Release"])
            XCTAssertEqual(agent.work.map(\.id.project), ["p", "p"])
            XCTAssertEqual(agent.work.first?.role, "reviewer")
            XCTAssertEqual(agent.work.first?.statedRole?.role, "tester")
            XCTAssertEqual(agent.work.first?.roleSummary, "Reviewer · stated: Tester")
            XCTAssertEqual(rows[2].agent.work.map(\.id.project), ["q"])
            model.setIncludeQuiet(true)
            try await waitForAgents { model.roster.page?.rows.count == 5 }
            XCTAssertEqual(model.roster.page?.rows.map(\.agent.session.id), ["a", "quiet", "shared", "shared", "service"])
            XCTAssertEqual(fixture.requests("/v1/agents/roster").map { agentArgs($0)["include_quiet"] }, [nil, "true"])
        }
    }

    func testExactOverviewStartsWithNotesAndPagesUsingTheSameScope() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch (request.path, agentArgs(request)["project_id"], agentArgs(request)["cursor"]) {
            case ("/v1/agents/roster", "p", _):
                rosterPage(reply, projects: [rosterProject("p", agents: [rosterAgent("selected")])])
            case ("/v1/agents/selected/overview", "p", _):
                overviewPage(reply, agent: rosterAgent("selected"), project: "p", notes: [Self.note("one")], next: "more")
            case ("/v1/agents/selected/received", "p", "more"):
                agentPage(reply, [Self.note("two")])
            case ("/v1/agents/selected/received", "p", nil):
                agentPage(reply, [Self.note("one")], next: "more")
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = AgentsModel()
            model.show(fixture.client, coverage: .init(project: "p", generation: "1"))
            try await waitForAgents { model.roster.page != nil }
            model.open(try Self.first(in: model), projectID: "p")
            try await waitForAgents { model.overview != nil }
            XCTAssertEqual(model.overview?.projects.map(\.id), ["p"])
            XCTAssertEqual(model.received.page?.rows.map(\.id.message), ["one"])
            XCTAssertTrue(fixture.requests("/v1/agents/selected/received").isEmpty)
            model.pageReceived(.next)
            try await waitForAgents { model.received.page?.rows.first?.id.message == "two" }
            model.pageReceived(.previous)
            try await waitForAgents { model.received.page?.rows.first?.id.message == "one" }
            XCTAssertEqual(fixture.requests("/v1/agents/selected/overview").count, 1)
        }
    }

    func testRosterRefusalDoesNotFallbackAndDelayedOverviewCannotReopenClosedSelection() async throws {
        let delayed = Record<LoopbackHTTPS.Reply>()
        let deny = Record<Bool>()
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/agents/roster" where deny.values.last == true:
                reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            case "/v1/agents/roster":
                rosterPage(reply, projects: [rosterProject("p", agents: [rosterAgent("selected")])])
            case "/v1/agents/selected/overview":
                delayed.add(reply)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = AgentsModel()
            model.show(fixture.client, coverage: .init(project: "p", generation: "1"))
            try await waitForAgents { model.roster.page != nil }
            model.open(try Self.first(in: model), projectID: "p")
            try await waitForAgents { !delayed.values.isEmpty }
            model.closeSession()
            let reply = try XCTUnwrap(delayed.values.first)
            overviewPage(reply, agent: rosterAgent("selected"), project: "p", notes: [Self.note("late")])
            deny.add(true)
            model.refresh()
            try await waitForAgents { model.issue != nil }
            XCTAssertNil(model.selection)
            XCTAssertNil(model.overview)
            XCTAssertNil(model.received.page)
            XCTAssertNil(model.roster.page)
            XCTAssertTrue(fixture.requests("/v1/agents").isEmpty)
        }
    }

    func testUnsupportedRosterUsesCurrentSessionsAndExactClaimPagesOncePerRefresh() async throws {
        let now = try XCTUnwrap(AgentWireTime.date("2026-12-07T17:00:00Z"))
        try await verifyLegacy(404, now: now)
        try await verifyLegacy(501, now: now)
    }

    func testLegacyActiveSessionAppearsInEachProjectWithOnlyItsScopedWork() async throws {
        let now = try XCTUnwrap(AgentWireTime.date("2026-12-07T17:00:00Z"))
        let legacy = LegacyRosterScenario(status: 404)
        let fixture = try OwnerFixture { request, reply, _ in legacy.read(request, reply: reply) }
        try await fixture.withSession { _ in
            let model = AgentsModel(now: { now })
            model.show(fixture.client, coverage: Self.coverage)
            try await waitForAgents { model.roster.page != nil }
            let rows = try XCTUnwrap(model.roster.page?.rows)
            let first = try XCTUnwrap(rows.first { $0.project.id == "p" }).agent
            let second = try XCTUnwrap(rows.first { $0.project.id == "q" }).agent
            XCTAssertEqual(first.session.id, second.session.id)
            XCTAssertEqual(first.work.map(\.id.project), ["p"])
            XCTAssertTrue(second.work.isEmpty)
            XCTAssertTrue(second.active)
        }
    }

    private func verifyLegacy(_ status: Int, now: Date) async throws {
        let legacy = LegacyRosterScenario(status: status)
        let fixture = try OwnerFixture { request, reply, _ in legacy.read(request, reply: reply) }
        try await fixture.withSession { _ in
            let model = AgentsModel(now: { now })
            let scope = AgentCoverage(project: "p", generation: "1", projectNames: ["p".opaqueID: "Aster Engine"])
            model.show(fixture.client, coverage: scope)
            try await waitForAgents { model.roster.page != nil }
            let rows = try XCTUnwrap(model.roster.page?.rows)
            XCTAssertEqual(rows.map(\.project.name), ["Aster Engine", "Aster Engine"])
            XCTAssertEqual(rows.map(\.computer.id), ["one", "one"])
            XCTAssertEqual(rows.map(\.computer.label), ["Main Mac", "Main Mac"])
            XCTAssertTrue(rows.allSatisfy { $0.computer.nameHelp == nil })
            XCTAssertEqual(rows.map(\.agent.session.id), ["claimed", "recent"])
            let claimed = try XCTUnwrap(rows.first?.agent)
            let claim = try XCTUnwrap(claimed.work.first)
            XCTAssertEqual(claim.role, "implementer")
            XCTAssertEqual(claim.since, "2026-12-07T14:01:00Z")
            XCTAssertEqual(claim.key, "A-1")
            XCTAssertTrue(legacy.assigneeReads.values.contains("quiet"))
            XCTAssertFalse(legacy.assigneeReads.values.contains("ended"))
            model.setIncludeQuiet(true)
            try await waitForAgents { Set((model.roster.page?.rows ?? []).map(\.computer.id)).count == 2 }
            let quiet = try XCTUnwrap(model.roster.page?.rows.first { $0.agent.session.id == "quiet" })
            XCTAssertEqual(quiet.computer.label, "Unnamed computer")
            XCTAssertEqual(quiet.computer.nameHelp, "fleet-le…-fixture")
            XCTAssertEqual(fixture.requests("/v1/agents/roster").count, 1)
            model.open(claimed, projectID: "p")
            try await waitForAgents { model.overview != nil }
            XCTAssertEqual(model.overview?.agent.session.id, "claimed")
            XCTAssertEqual(fixture.requests("/v1/agents/claimed/overview").count, 1)
            XCTAssertEqual(fixture.requests("/v1/agents/claimed/received").count, 1)
            model.refresh()
            try await waitForAgents { fixture.requests("/v1/agents/roster").count == 2 && !model.loading }
        }
    }

    private static func first(in model: AgentsModel) throws -> AgentRosterAgent {
        try XCTUnwrap(model.roster.page?.rows.first?.agent)
    }

    nonisolated private static let coverage = AgentCoverage(
        project: nil, generation: nil, visibleGrants: ["p".opaqueID: "1", "q".opaqueID: "1"]
    )

    nonisolated private static func rosterFixture(includeQuiet: Bool) -> [[String: Any]] {
        var shared = rosterAgent("shared")
        shared["work"] = [
            work("g", project: "p", kind: "triage", key: "Release", since: "2026-12-07T10:00:00Z"),
            work("t", project: "p", kind: "ticket", key: "A-3", since: "2026-12-07T12:00:00Z"),
        ]
        var harbor = shared
        harbor["work"] = [work("q-t", project: "q", kind: "ticket", key: "H-1", since: "2026-12-07T11:00:00Z")]
        var mac = [shared, rosterAgent("a")]
        if includeQuiet { mac.append(rosterAgent("quiet", state: "quiet")) }
        return [
            ["project_id": "q", "project_name": "Harbor", "computers": [computer("mac", label: "Desk", agents: [harbor])]],
            ["project_id": "p", "project_name": "Aster Engine", "computers": [
                computer("linux", label: "Server", agents: [rosterAgent("service")]), computer("mac", label: "Desk", agents: mac),
            ]],
        ]
    }

    nonisolated private static func computer(_ id: String, label: String, agents: [[String: Any]]) -> [String: Any] {
        ["computer_id": id, "name": label, "name_source": "reported", "platform": id == "mac" ? "macos" : "linux",
         "agents": agents]
    }

    nonisolated private static func work(_ id: String, project: String, kind: String, key: String, since: String) -> [String: Any] {
        ["id": id, "project_id": project, "kind": kind, "key": key, "title": key, "status": "active", "since": since,
         "role": kind == "ticket" ? "reviewer" : "orchestrator",
         "stated_role": ["role": "tester", "note": "Working through regression cases", "stated_at": since]]
    }

    nonisolated private static func note(_ id: String) -> [String: Any] {
        ["project_id": "p", "task_id": NSNull(), "message_id": id, "sender": "Fixture", "origin": "human_ui",
         "kind": "note", "created_at": "2026-12-07T15:00:00Z", "body_preview": id, "body_truncated": false,
         "receipt": ["recipient_session_id": "selected", "delivery_id": id, "state": "queued"]]
    }
}

private final class LegacyRosterScenario: Sendable {
    private static let unnamedIssuer = "fleet-legacy-agent-for-fixture"
    let status: Int
    let assigneeReads = Record<String>()

    init(status: Int) { self.status = status }

    func read(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        let args = agentArgs(request)
        switch request.path {
        case "/v1/agents/roster":
            reply.json(status, ["error": ["code": status == 404 ? "NOT_FOUND" : "NOT_IMPLEMENTED"]])
        case "/v1/agents" where ["p", "q"].contains(args["project_id"] ?? ""):
            legacyPage(args, reply: reply)
        case "/v1/projects/p/tickets":
            work(args, reply: reply)
        case "/v1/projects/q/tickets":
            work([:], reply: reply)
        case "/v1/projects/p/tickets/a/context":
            XCTAssertEqual(args["expected_revision"], "4")
            OwnerFixture.respond(reply, data: [
                "project_id": "p", "task": ["project_id": "p", "id": "a", "revision": 4],
                "has_more_records": true, "next_history_cursor": "unused",
                "collections": ["attempts": [["project_id": "p", "task_id": "a", "id": "attempt", "session_id": "claimed",
                                               "state": "active", "phase": "implementation", "started_at": "2026-12-07T14:01:00Z"]]],
            ])
        case "/v1/agents/claimed/overview":
            reply.json(404, ["error": ["code": "NOT_FOUND"]])
        case "/v1/agents/claimed/received":
            XCTAssertEqual(args["project_id"], "p")
            agentPage(reply, [])
        default: return false
        }
        return true
    }

    private func legacyPage(_ args: [String: String], reply: LoopbackHTTPS.Reply) {
        if args["project_id"] == "q" {
            let rows: [[String: Any]] = args["machine_id"] == nil ?
                [["machine_id": "one", "label": "Main Mac"]] : [agentSession("claimed", machine: "one", lastObserved: nil)]
            agentPage(reply, rows)
            return
        }
        switch (args["machine_id"], args["cursor"]) {
        case (nil, "second"):
            agentPage(reply, [["machine_id": Self.unnamedIssuer, "label": Self.unnamedIssuer]])
        case (nil, _):
            agentPage(reply, [["machine_id": "one", "name": "Computer", "label": " Main Mac "],
                              ["machine_id": "empty", "label": "Spare"]], next: "second")
        case ("one", "more"):
            var recent = agentSession("recent", machine: "one", lastObserved: "2026-12-07T16:00:00Z")
            recent["observation_state"] = "observed"
            agentPage(reply, [recent])
        case ("one", _):
            let rows = [agentSession("claimed", machine: "one", lastObserved: nil), agentSession("ended", machine: "one", state: "ended")]
            agentPage(reply, rows, next: "more")
        case (Self.unnamedIssuer, _):
            agentPage(reply, [agentSession("quiet", machine: Self.unnamedIssuer, lastObserved: "2026-12-07T16:30:00Z")])
        default:
            agentPage(reply, [])
        }
    }

    private func work(_ args: [String: String], reply: LoopbackHTTPS.Reply) {
        let assignee = Self.assignee(args["filter"]) ?? ""
        assigneeReads.add(assignee)
        let task: [String: Any] = ["id": "a", "project_id": "p", "key": "A-1", "title": "Render preview",
                                   "status_category": "active", "active_attempt_id": "attempt", "revision": 4]
        let matches = assignee == "claimed" ? [task] : []
        OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": [
            "tasks": matches, "triages": [], "ordinary_ids": matches.isEmpty ? [] : ["a"],
            "matched_count": matches.count, "scoped_count": 1, "has_more": false,
        ]])
    }

    private static func assignee(_ filter: String?) -> String? {
        guard let filter else { return nil }
        var base64 = filter.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        base64 += String(repeating: "=", count: (4 - base64.count % 4) % 4)
        guard let bytes = Data(base64Encoded: base64),
              let fields = try? JSONSerialization.jsonObject(with: bytes) as? [String: [String: Any]] else { return nil }
        return fields["view"]?["actual_assignee"] as? String
    }
}
