import ChecklistOwner
import ChecklistTicketActions
import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

@MainActor
final class TicketMutationJournalTests: XCTestCase {
    func testEditingAndChangingLinksKeepsOneCommandAtTheDisplayedRevision() async throws {
        let held = HeldReplies()
        let fixture = try OwnerFixture { request, reply, service in
            switch (request.method, request.path) {
            case ("GET", "/v1/projects/p/tickets/t1"), ("GET", "/v1/projects/p/tickets/t2"):
                let id = request.path.hasSuffix("t1") ? "t1" : "t2"
                OwnerFixture.respond(reply, data: ["id": id, "project_id": "p", "revision": 5, "title": "Original"])
            case ("POST", "/v1/commands/task_edit"), ("POST", "/v1/commands/task_link"):
                held.answer {
                    OwnerFixture.accept(request, using: service, reply, data: ["id": "t1", "project_id": "p", "revision": 6])
                }
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let source = try await TicketRevision.fetch(WatchID("p", "t1"), using: fixture.client)
            let channel = TicketActionChannel(client: fixture.client, screen: source.id, active: { true })
            for command in try mutations(source) {
                fixture.device.permit()
                let path = "/v1/commands/" + command.method.rawValue
                let previous = fixture.requests(path).count
                let admissions = fixture.requests("/v1/command-admissions").count
                let first = try await held.whileHeld({ try await channel.send(command) }) {
                    try await self.repeatWhilePending(channel, command: command)
                }
                guard case .committed(let id, let value) = first else { return XCTFail("Missing receipt") }
                _ = try await channel.finish(id, command: command, result: value)
                let signed = try XCTUnwrap(fixture.requests(path).last)
                XCTAssertEqual(signed.headers["checklist-command-id"], id)
                XCTAssertEqual(signed.fields["expected_revision"] as? Int, 5)
                XCTAssertEqual(signed.fields["task_id"] as? String, "t1")
                XCTAssertEqual(fixture.requests(path).count, previous + 1)
                XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1)
                let remaining = try await channel.pending()
                XCTAssertNil(remaining)
            }
        }
    }

    private func repeatWhilePending(_ channel: TicketActionChannel, command: TicketMutation) async throws {
        let pending = try await channel.pending()
        let saved = try XCTUnwrap(pending)
        XCTAssertEqual(saved.command, command)
        do {
            _ = try await channel.send(command)
            XCTFail("Repeat admitted while the original request was pending")
        } catch ClientError.outcomeUnknown(let id) {
            XCTAssertEqual(id, saved.id)
        }
    }

    private func mutations(_ target: TicketActionTarget) throws -> [TicketMutation] {
        var edit = try TicketEditDraft(target)
        edit.content.title = "Revised title"
        edit.content.brief = "Revised brief"
        var commands = [try edit.command()]
        let other = WatchID("p", "t2")
        for kind in TicketRelationKind.allCases {
            commands.append(try kind.link(from: target, to: other, required: false))
        }
        commands.append(try TicketRelationKind.dependency.link(from: target, to: other, required: true))
        let relation = try XCTUnwrap(TicketRelation(.object([
            "id": .string("relation"), "project_id": .string("p"), "relation": .string("related_to"),
            "source_task_id": .string("t1"), "target_task_id": .string("t2"),
        ]), visible: target.id))
        commands.append(try relation.removal(source: XCTUnwrap(target.revision)))
        return commands
    }
}
