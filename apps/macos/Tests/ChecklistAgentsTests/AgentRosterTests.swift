import Foundation
import XCTest
@testable import ChecklistApp
import ChecklistOwner
@testable import ChecklistTransport

final class AgentRosterTests: XCTestCase, @unchecked Sendable {
    func testRosterPagesExactComputersAndRetainedSessionsWithProjectCoverage() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/agents" else { return false }
            switch (agentArgs(request)["project_id"], agentArgs(request)["machine_id"], agentArgs(request)["cursor"],
                    agentArgs(request)["include_ended"]) {
            case ("p", nil, _, _):
                agentPage(reply, [["machine_id": "one", "label": "Linked"]])
            case (nil, nil, "computers-2", _):
                agentPage(reply, [["machine_id": "unknown"]])
            case (nil, nil, nil, _):
                agentPage(reply, [["machine_id": "one", "label": "Linked", "last_verified_contact_at": "then"],
                                  ["machine_id": "unlinked", "label": "Unlinked"]], next: "computers-2")
            case (nil, "unknown", _, "true"):
                agentPage(reply, [agentSession("retained", machine: nil, state: "ended", lastObserved: nil)])
            case (nil, "unlinked", _, _):
                agentPage(reply, [])
            case ("p", "one", "sessions-2", _):
                agentPage(reply, [agentSession("next", machine: "one")])
            case ("p", "one", nil, _):
                agentPage(reply, [agentSession("quiet", machine: "one", lastObserved: nil)], next: "sessions-2")
            default:
                reply.json(400, ["error": ["code": "INVALID_INPUT"]])
            }
            return true
        }
        try await fixture.withSession { _ in
            let reads = AgentReads(client: fixture.client)
            let first = try await reads.computers(project: nil, cursor: nil, generation: nil)
            XCTAssertEqual(first.rows.map(\.id), ["one", "unlinked"])
            XCTAssertEqual(first.rows.first?.lastVerifiedContact, "then")
            let second = try await reads.computers(project: nil, cursor: first.next, generation: nil)
            XCTAssertEqual(second.rows.map(\.label), ["Unnamed computer"])
            XCTAssertNil(second.rows.first?.nameHelp)
            try await assertLegacyUnlinkedAndRetained(reads)
            let filtered = try await reads.computers(project: "p", cursor: nil, generation: "1")
            XCTAssertEqual(filtered.rows.map(\.id), ["one"])
            let sessions = try await reads.sessions(machine: "one", project: "p", includeEnded: false,
                                                   cursor: nil, generation: "1")
            XCTAssertEqual(sessions.rows.first?.state, "current")
            XCTAssertNil(sessions.rows.first?.lastObserved)
            let next = try await reads.sessions(machine: "one", project: "p", includeEnded: false,
                                               cursor: sessions.next, generation: "1")
            XCTAssertEqual(next.rows.map(\.id), ["next"])
            XCTAssertTrue(fixture.requests("/v1/agents").allSatisfy { agentArgs($0)["limit"] == "25" })
        }
    }

    private func assertLegacyUnlinkedAndRetained(_ reads: AgentReads) async throws {
        let unlinked = try await reads.sessions(machine: "unlinked", project: nil, includeEnded: false, cursor: nil, generation: nil)
        XCTAssertTrue(unlinked.rows.isEmpty)
        let retained = try await reads.sessions(machine: "unknown", project: nil, includeEnded: true, cursor: nil, generation: nil)
        XCTAssertEqual(retained.rows.first?.state, "ended")
    }

    func testReceivedKeepsExactCopiesOriginAndSameKeyAcrossProjects() async throws {
        let kinds = ["owner_direction", "answer", "verdict", "takeover", "handoff", "health", "note"]
        let states = ["saved_for_pickup", "queued", "relayed", "held", "refused", "failed", "uncertain",
                      "fenced", "acknowledged", "received", nil]
        let phases = ["Saved for pickup", "Queued", "Relayed", "Held", "Refused", "Failed", "Uncertain",
                      "Fenced", "Received", "Unavailable", "Unavailable"]
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/agents/selected/received" else { return false }
            var rows = states.enumerated().map { index, state in
                agentMessage(id: "repeat", kind: kinds[index % kinds.count],
                             receipt: .init(delivery: "d-\(index)", state: state))
            }
            rows.append(agentMessage(id: "wrong", receipt: .init(delivery: "foreign", recipient: "other")))
            rows.append(agentMessage(id: "general", receipt: .init(delivery: nil)))
            rows.append(agentMessage(ticket: .init(id: nil), id: "plain", truncated: true, receipt: .init(delivery: "plain")))
            rows.append(agentMessage(ticket: .init(project: "q", id: "t2"), id: "q", receipt: .init(delivery: "q")))
            agentPage(reply, rows)
            return true
        }
        try await fixture.withSession { _ in
            let page = try await AgentReads(client: fixture.client).received(session: "selected", project: nil, cursor: nil,
                                                                            generation: nil)
            let groups = AgentMessageGroup.group(page.rows)
            XCTAssertEqual(groups.map(\.title), ["EX-1", "No ticket", "EX-1"])
            XCTAssertEqual(groups.map(\.id.ticket), [WatchID("p", "t"), nil, WatchID("q", "t2")])
            XCTAssertEqual(groups[0].messages.map(\.evidence.title), phases)
            XCTAssertEqual(Set(groups[0].messages.map(\.kind)), Set(kinds))
            XCTAssertEqual(Set(groups[0].messages.map(\.origin)), ["human_ui"])
            XCTAssertEqual(Set(groups[0].messages.map(\.id)).count, states.count)
            XCTAssertEqual(groups[1].messages.first?.id.message, "plain")
            XCTAssertTrue(groups[1].messages.first?.truncated == true)
        }
    }

    func testReceivedGroupsByteDistinctTicketsAndProjects() throws {
        let composed = "health-é"
        let decomposed = "health-e\u{301}"
        let rows = try [
            agentMessage(ticket: .init(project: composed, id: composed)),
            agentMessage(ticket: .init(project: composed, id: decomposed), receipt: .init(delivery: "two")),
            agentMessage(ticket: .init(project: decomposed, id: composed)),
        ].map { row in
            try XCTUnwrap(AgentMessage(wire(row), session: "selected", project: nil))
        }
        let groups = AgentMessageGroup.group(rows)
        XCTAssertEqual(groups.count, 3)
        XCTAssertEqual(Set(groups.compactMap(\.id.ticket)).count, 3)
        XCTAssertEqual(Set(rows.map(\.id)).count, 3)
        let foreign = try wire(agentMessage(receipt: .init(recipient: decomposed)))
        XCTAssertNil(try AgentMessage(foreign, session: composed, project: nil))
    }

    func testFlatReceivedWireRequiresRecipientAndRecordedAcknowledgment() throws {
        var row: [String: Any] = [
            "project_id": "p", "task_id": "t", "task_key": "EX-1", "status_category": "done",
            "message_id": "message", "sender": ["id": "issuer", "session_id": "writer", "display_name": "Writer"],
            "origin": "human_ui", "kind": "note", "created_at": "sent", "body_preview": "literal", "body_truncated": true,
            "delivery_id": "delivery", "recipient_generation": "1", "state": "addressed", "external_outcome": "relayed",
            "delivery_created_at": "recorded", "delivery_updated_at": "updated", "received": true,
        ]
        XCTAssertNil(try AgentMessage(wire(row), session: "selected", project: "p"))
        row["recipient_session_id"] = "selected"
        let unacknowledged = try XCTUnwrap(AgentMessage(wire(row), session: "selected", project: "p"))
        XCTAssertEqual(unacknowledged.evidence.title, "Addressed")
        row["acknowledged_at"] = "ack time"
        let acknowledged = try XCTUnwrap(AgentMessage(wire(row), session: "selected", project: "p"))
        XCTAssertEqual(acknowledged.sender, "Writer")
        XCTAssertEqual(acknowledged.preview, "literal")
        XCTAssertTrue(acknowledged.truncated)
        XCTAssertEqual(acknowledged.ticketStatus, "done")
        XCTAssertEqual(acknowledged.evidence.state, "addressed")
        XCTAssertEqual(acknowledged.evidence.title, "Received")
        XCTAssertEqual(acknowledged.evidence.outcome, "relayed")
        XCTAssertEqual(acknowledged.evidence.recordedAt, "recorded")
        XCTAssertEqual(acknowledged.evidence.updatedAt, "updated")
        XCTAssertEqual(acknowledged.evidence.acknowledgedAt, "ack time")

        row["received"] = false
        row["delivery_id"] = nil
        row["routing_id"] = "route"
        let retained = try XCTUnwrap(AgentMessage(wire(row), session: "selected", project: "p"))
        XCTAssertNil(retained.id.delivery)
        XCTAssertEqual(retained.id.routing, "route".opaqueID)
        XCTAssertEqual(retained.evidence.title, "Addressed")
    }

    @MainActor func testLaterPageSelectionSurvivesSessionEventRefreshAndRosterCursorReset() async throws {
        let revision = Record<String>()
        revision.add("initial")
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/agents/roster" where agentArgs(request)["cursor"] == "expired" && revision.values.last == "reset":
                revision.add("replaced")
                reply.json(409, ["error": ["code": "CURSOR_RESET"]])
            case "/v1/agents/roster" where agentArgs(request)["cursor"] != nil:
                let agents = (0..<25).map { rosterAgent("first-\($0)") }
                rosterPage(reply, projects: [pagedAgentRosterProject("p", name: "Zulu", computer: "Ada workstation", agents: agents)])
            case "/v1/agents/roster":
                let project = pagedAgentRosterProject("q", name: "Alpha", computer: "Zebra machine", agents: [rosterAgent("selected")])
                rosterPage(reply, projects: [project],
                           next: revision.values.last == "replaced" ? "fresh" : "expired")
            case "/v1/agents/selected/overview":
                let note = agentMessage(ticket: .init(project: "q"))
                overviewPage(reply, agent: rosterAgent("selected", seen: revision.values.last), project: "q", notes: [note])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let client = fixture.client
            let model = AgentsModel()
            model.show(client, coverage: .init(project: nil, generation: nil, visibleGrants: ["p".opaqueID: "1", "q".opaqueID: "1"]))
            try await waitForAgents { model.roster.page != nil }
            XCTAssertEqual(model.roster.page?.rows.first?.project.id, "p")
            model.pageRoster(.next)
            try await waitForAgents { model.roster.page?.rows.first?.project.id == "q" }
            try await selectAgent("selected", in: "q", model: model)
            XCTAssertEqual(model.roster.cursor, "25")
            XCTAssertEqual(model.selection?.projectID, "q")
            XCTAssertEqual(agentArgs(try XCTUnwrap(fixture.requests("/v1/agents/selected/overview").last))["project_id"], "q")

            revision.add("event")
            let event = try JSONDecoder().decode(ResourceInvalidation.self, from: JSONEncoder().encode([
                "event_id": "session-change", "entity_kind": "session", "entity_id": "selected",
                "project_id": "q", "kind": "updated",
            ]))
            try await model.reconcile(nil, changes: [event], generation: .init(limit: .seconds(5)), client: client)
            XCTAssertEqual(model.session?.lastObserved, "event")
            XCTAssertNotNil(model.received.page)

            revision.add("manual")
            model.refresh()
            try await waitForAgents { model.session?.lastObserved == "manual" && !model.loading }
            revision.add("reset")
            model.refresh()
            try await waitForAgents { revision.values.last == "replaced" && !model.loading }
            XCTAssertEqual(model.session?.id, "selected")
            XCTAssertNotNil(model.received.page)
            XCTAssertEqual(model.roster.page?.rows.first?.project.id, "p")
            XCTAssertNil(model.roster.cursor)
            XCTAssertEqual(agentArgs(try XCTUnwrap(fixture.requests("/v1/agents/roster").last))["cursor"], "fresh")
        }
    }

    @MainActor func testSelectedMessageReadsLiteralFullTextAndDiscardsOldSelection() async throws {
        let text = String(repeating: "**literal** café\n", count: 18_000)
        let delayed = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/agents/roster":
                rosterPage(reply, projects: [rosterProject("p", agents: [rosterAgent("selected"), rosterAgent("other")])])
            case "/v1/agents/selected/received" where agentArgs(request)["message_id"] == "plain":
                reply.send(200, bytes: Data(text.utf8), headers: [
                    "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store",
                ])
            case "/v1/agents/selected/received" where agentArgs(request)["message_id"] == "delayed":
                delayed.add(reply)
            case "/v1/agents/selected/overview":
                let notes = [agentMessage(ticket: .init(id: nil), id: "plain", truncated: true), agentMessage(id: "delayed")]
                overviewPage(reply, agent: rosterAgent("selected"), project: "p", notes: notes)
            case "/v1/agents/other/overview":
                let notes = [agentMessage(ticket: .init(id: nil), id: "plain", receipt: .init(recipient: "other"))]
                overviewPage(reply, agent: rosterAgent("other"), project: "p", notes: notes)
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let client = fixture.client
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                              confirmedServerID: fixture.service.serverID)
        let model = AgentsModel()
        let scope = AgentCoverage(project: nil, generation: nil, visibleGrants: ["p".opaqueID: "1"])
        model.show(client, coverage: scope)
        try await waitForAgents { model.roster.page != nil }
        try await selectAgent("selected", in: "p", model: model)
        XCTAssertEqual(model.received.page?.rows.count, 2)
        let rows = try XCTUnwrap(model.received.page?.rows)
        let fullText = try await model.messageText(rows[0].id, session: "selected", coverage: scope)
        XCTAssertTrue(fullText == text)
        let request = try XCTUnwrap(fixture.requests("/v1/agents/selected/received").last)
        XCTAssertEqual(request.headers["accept"], "text/plain")
        XCTAssertEqual(agentArgs(request), ["project_id": "p", "message_id": "plain"])

        let old = Task { try await model.messageText(rows[1].id, session: "selected", coverage: scope) }
        defer { old.cancel() }
        try await waitForAgents { delayed.values.count == 1 }
        try await selectAgent("other", in: "p", model: model)
        try XCTUnwrap(delayed.values.first).send(200, bytes: Data("Old body".utf8), headers: [
            "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store",
        ])
        do {
            _ = try await old.value
            XCTFail("The earlier session's body was returned")
        } catch is CancellationError { }
        await client.close()
    }

    @MainActor func testSingleMockStreamReconcilesReceiptTicketResetAndScopeRevocation() async throws {
        let scenario = AgentStreamScenario()
        let fixture = try OwnerFixture { request, reply, _ in
            scenario.route(request, reply)
        }
        defer { fixture.server.close() }
        let client = fixture.client
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                              confirmedServerID: fixture.service.serverID)
        let model = AgentsModel()
        let watcher = WatchModel()
        let inbox = OwnerInboxModel()
        let connection = ConnectionModel(windowSmoke: true, client: client)
        connection.watcher = watcher
        connection.inbox = inbox
        connection.agents = model
        let phase = Record<StreamStatus>()
        let streamTask = Task {
            try await client.watch { bootstrap, changes, generation in
                try await connection.apply(bootstrap, changes: changes, generation: generation, from: client)
            } status: { _ = phase.add($0) }
        }
        defer { streamTask.cancel() }
        try await waitForAgents { phase.values.last == .current && inbox.count == 0 && watcher.tickets.value != nil }
        model.show(client, coverage: .init(project: "p", generation: "1"))
        try await waitForAgents { model.roster.page != nil }
        try await selectAgent("selected", in: "p", model: model)
        let original = try XCTUnwrap(model.received.page?.rows.first)
        let live = try XCTUnwrap(scenario.streams.values.first)

        scenario.delivery.add("acknowledged")
        live.write(ActivityFrame.change("ack", cursor: "c2", project: "p", entity: .init(kind: "delivery")))
        try await waitForAgents { model.received.page?.rows.first?.evidence.title == "Received" }
        XCTAssertEqual(model.session?.id, "selected")

        try await assertTicketHistory(in: model, original: original, stream: live, scenario: scenario)
        XCTAssertEqual(fixture.requests("/v1/events").count, 1)
        XCTAssertTrue(fixture.requests("/v1/commands/message_send").isEmpty)

        try await assertReplayResetAndRevocation(in: model, fixture: fixture, stream: live, scenario: scenario)
        streamTask.cancel()
        _ = await streamTask.result
        await client.close()
    }

    @MainActor private func selectAgent(_ id: String, in project: String, model: AgentsModel) async throws {
        let rowID = AgentRosterRowID(project, id)
        let agent = try XCTUnwrap(model.roster.page?.rows.first { $0.id == rowID }?.agent)
        model.open(agent, projectID: project)
        try await waitForAgents { model.session?.id == id && model.received.page != nil }
    }

    @MainActor private func assertTicketHistory(
        in model: AgentsModel, original: AgentMessage, stream live: LoopbackHTTPS.Reply, scenario: AgentStreamScenario
    ) async throws {
        for (offset, status) in ["done", "canceled", "active"].enumerated() {
            scenario.states.add(status)
            live.write(ActivityFrame.change("ticket-\(offset)", cursor: "t\(offset)", project: "p", entity: .init(kind: "task")))
            try await waitForAgents { model.received.page?.rows.first?.ticketStatus == status }
            let group = try XCTUnwrap(AgentMessageGroup.group(model.received.page?.rows ?? []).first)
            XCTAssertEqual(group.id, original.group)
            XCTAssertEqual(group.history, status != "active")
            XCTAssertEqual(group.writable, status == "active")
        }
    }

    @MainActor private func assertReplayResetAndRevocation(
        in model: AgentsModel, fixture: OwnerFixture, stream live: LoopbackHTTPS.Reply, scenario: AgentStreamScenario
    ) async throws {
        scenario.delivery.add("relayed")
        live.write(ActivityFrame.change("relay", cursor: "c3", project: "p", entity: .init(kind: "delivery")))
        try await waitForAgents { scenario.streams.values.count == 2 && model.roster.page != nil }
        XCTAssertEqual(scenario.unavailable.values, [true])
        XCTAssertEqual(fixture.requests("/v1/events").last?.headers["last-event-id"], "t2")
        let replay = try XCTUnwrap(scenario.streams.values.last)
        replay.write(ActivityFrame.change("relay", cursor: "c3", project: "p", entity: .init(kind: "delivery")))
        replay.write(ActivityFrame.ready("c3"))
        try await waitForAgents { model.received.page?.rows.first?.evidence.title == "Relayed" }

        replay.write(ActivityFrame.reset)
        replay.end()
        try await waitForAgents { scenario.streams.values.count == 3 && model.roster.page != nil }
        XCTAssertNil(model.received.page)
        XCTAssertNil(model.session)

        try await selectAgent("selected", in: "p", model: model)
        scenario.streams.values.last?.write(ActivityFrame.change(
            "revoked", cursor: "r2", project: "p", entity: .init(kind: "grant"), kind: "grant_revoked"
        ))
        try await waitForAgents { model.issue == "Project access was revoked." }
        XCTAssertNil(model.received.page)
        XCTAssertNil(model.overview)
        XCTAssertNil(model.roster.page)
    }
}

private final class AgentStreamScenario: Sendable {
    let streams = Record<LoopbackHTTPS.Reply>()
    let states = Record<String>()
    let delivery = Record<String>()
    let unavailable = Record<Bool>()

    init() {
        states.add("active")
        delivery.add("queued")
    }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.method == "GET" else { return false }
        switch request.path {
        case "/v1/events":
            reply.stream()
            if request.headers["last-event-id"] == nil { reply.write(ActivityFrame.ready("ready")) }
            streams.add(reply)
        case "/v1/orchestrator":
            OwnerFixture.respond(reply, data: ["designation": NSNull()])
        case "/v1/projects":
            OwnerFixture.respond(reply, data: ["projects": [["id": "p", "name": "P", "grant_generation": "1"]]])
        case "/v1/tickets":
            OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": [
                "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 0,
                "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
            ]])
        case "/v1/workspace":
            OwnerFixture.respond(reply, data: ["owner_inbox": [
                "version": 1, "status": "open", "actionable_count": 0, "rows": [], "has_more": false,
            ]])
        case "/v1/agents/roster":
            rosterPage(reply, projects: [rosterProject("p", agents: [rosterAgent("selected")])])
        case "/v1/agents/selected/overview":
            guard agentArgs(request)["project_id"] == "p" else { return false }
            if delivery.values.last == "relayed", unavailable.values.isEmpty {
                unavailable.add(true)
                reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE"]])
                return true
            }
            let note = agentMessage(ticket: .init(status: states.values.last ?? "active"),
                                    receipt: .init(state: delivery.values.last ?? "queued"))
            overviewPage(reply, agent: rosterAgent("selected"), project: "p", notes: [note])
        default: return false
        }
        return true
    }
}

func agentArgs(_ request: LoopbackHTTPS.Request) -> [String: String] {
    let items = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
    return Dictionary(items.map { ($0.name, $0.value ?? "") }, uniquingKeysWith: { first, _ in first })
}

func agentPage(_ reply: LoopbackHTTPS.Reply, _ rows: [[String: Any]], next: String? = nil,
               generation: String? = nil) {
    let target = generation.map { ["recipient_generation": $0] }
    OwnerFixture.respond(reply, data: ["items": rows, "has_more": next != nil, "next_cursor": next as Any? ?? NSNull(),
                                       "send_target": target as Any? ?? NSNull()])
}

func agentSession(_ id: String, machine: String?, state: String = "current", lastObserved: String? = "then") -> [String: Any] {
    ["session_id": id, "machine_id": machine as Any? ?? NSNull(), "label": id, "provider": "codex",
     "state": state, "observation_state": "unknown", "last_observed_at": lastObserved as Any? ?? NSNull()]
}

func rosterPage(_ reply: LoopbackHTTPS.Reply, projects: [[String: Any]], next: String? = nil) {
    OwnerFixture.respond(reply, data: ["items": projects, "next": next as Any? ?? NSNull()])
}

func rosterProject(_ id: String, agents: [[String: Any]]) -> [String: Any] {
    ["project_id": id, "project_name": id.uppercased(), "computers": [
        ["machine_id": "one", "label": "Studio computer", "platform": "macos", "agents": agents],
    ]]
}

private func pagedAgentRosterProject(_ id: String, name: String, computer: String,
                                     agents: [[String: Any]]) -> [String: Any] {
    ["project_id": id, "project_name": name, "computers": [
        ["computer_id": id, "name": computer, "name_source": "reported", "platform": "macos", "agents": agents],
    ]]
}

func rosterAgent(_ id: String, seen: String? = "2026-12-07T16:42:00Z", state: String = "active") -> [String: Any] {
    ["session_id": id, "label": id, "provider": "codex", "model": "Sol",
     "state": state, "last_seen": seen as Any? ?? NSNull(), "started_at": "2026-12-07T12:00:00Z",
     "stated_role": NSNull(), "work": []]
}

func overviewPage(_ reply: LoopbackHTTPS.Reply, agent: [String: Any], project: String,
                  notes: [[String: Any]], next: String? = nil) {
    var row = agent
    row["computer"] = ["machine_id": "one", "label": "Studio computer", "platform": "macos"]
    row["projects"] = [["project_id": project, "project_name": project.uppercased()]]
    row["received"] = ["items": notes, "next": next as Any? ?? NSNull()]
    OwnerFixture.respond(reply, data: row)
}

private struct AgentReceiptFixture {
    var delivery: String? = "d"
    var recipient = "selected"
    var state: String? = "queued"

    var fields: [String: Any] {
        ["recipient_session_id": recipient, "delivery_id": delivery as Any? ?? NSNull(),
         "recipient_generation": state == "fenced" ? "1" : "2", "state": state as Any? ?? NSNull(),
         "acknowledged_at": state == "acknowledged" ? "ack time" as Any : NSNull()]
    }
}

private struct AgentTicketFixture {
    var project = "p"
    var id: String? = "t"
    var status = "active"
}

private func agentMessage(
    ticket: AgentTicketFixture = .init(), id: String = "m", kind: String = "note",
    truncated: Bool = false, receipt: AgentReceiptFixture = .init()
) -> [String: Any] {
    ["project_id": ticket.project, "task_id": ticket.id as Any? ?? NSNull(), "task_key": "EX-1",
     "ticket_status_category": ticket.status, "message_id": id, "sender": "Fixture sender", "origin": "human_ui",
     "kind": kind, "created_at": "then", "truncated": truncated, "text_preview": "**literal**",
     "receipt": receipt.fields]
}

@MainActor
func waitForAgents(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now + .seconds(8)
    while !condition() {
        guard ContinuousClock.now < deadline else { throw ClientError.offline }
        try await Task.sleep(for: .milliseconds(20))
    }
}
