import ChecklistTestFixtures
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

    func testReceivedKeepsExactCopiesOriginAndSameKeyAcrossProjects() throws {
        let kinds = ["owner_direction", "answer", "verdict", "takeover", "handoff", "health", "note"]
        let states = ["saved_for_pickup", "queued", "relayed", "held", "refused", "failed", "uncertain",
                      "fenced", "acknowledged", "received", nil]
        let phases = ["Saved for pickup", "Queued", "Relayed", "Held", "Refused", "Failed", "Uncertain",
                      "Fenced", "Received", "Unavailable", "Unavailable"]
        var rows = states.enumerated().map { index, state in
            agentMessage(id: "repeat", kind: kinds[index % kinds.count],
                         receipt: .init(delivery: "d-\(index)", state: state))
        }
        rows.append(agentMessage(id: "wrong", receipt: .init(delivery: "foreign", recipient: "other")))
        rows.append(agentMessage(id: "general", receipt: .init(delivery: nil)))
        rows.append(agentMessage(ticket: .init(id: nil), id: "plain", truncated: true, receipt: .init(delivery: "plain")))
        rows.append(agentMessage(ticket: .init(project: "q", id: "t2"), id: "q", receipt: .init(delivery: "q")))
        let payload = try wire(["items": rows, "next": NSNull()])
        let page = try AgentMessage.page(payload, session: "selected", project: nil)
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

func rosterAgent(_ id: String, seen: String? = "2026-12-07T16:42:00Z", state: String = "active") -> [String: Any] {
    ["session_id": id, "label": id, "provider": "codex", "model": "Sol",
     "state": state, "last_seen": seen as Any? ?? NSNull(), "started_at": "2026-12-07T12:00:00Z",
     "stated_role": NSNull(), "work": []]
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
